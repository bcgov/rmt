//! A fake OpenTelemetry collector, which keeps what it receives for the test. It accepts
//! everything, unless the test says otherwise.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

use opentelemetry_proto::tonic::{
    collector::{
        metrics::v1::{
            ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse,
        },
        trace::v1::{
            ExportTracePartialSuccess, ExportTraceServiceRequest, ExportTraceServiceResponse,
        },
    },
    common::v1::{KeyValue, any_value},
    metrics::v1::{Metric, ResourceMetrics},
    trace::v1::{ResourceSpans, Span},
};
use prost::Message;

pub struct Collector {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<Export>>>,
    /// Locked while no request is to be answered.
    answer: Arc<Mutex<Answer>>,
}

/// What the body of each answer says. `None` accepts everything without a word.
type Answer = Option<Body>;

#[derive(Clone, Copy)]
enum Body {
    /// How many items were rejected, and the message.
    PartialSuccess(i64, &'static str),
    /// Sent as it is, although it is no OTLP response.
    Other(&'static str),
}

/// One OTLP request, as it arrived.
#[derive(Clone)]
pub struct Export {
    pub path: String,
    /// The request line and the headers.
    pub head: String,
    pub body: Vec<u8>,
}

impl Collector {
    /// Listens on a free port until the test process ends.
    pub fn start() -> Self {
        Self::serve_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
    }

    pub fn serve_on(listener: TcpListener) -> Self {
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&requests);
        let answer = Arc::new(Mutex::new(None));
        let shared = Arc::clone(&answer);
        thread::spawn(move || {
            for connection in listener.incoming() {
                let received = Arc::clone(&received);
                let shared = Arc::clone(&shared);
                thread::spawn(move || serve(connection.unwrap(), &received, &shared));
            }
        });
        Self {
            address,
            requests,
            answer,
        }
    }

    /// Answers no request until the result is dropped.
    pub fn stall(&self) -> MutexGuard<'_, impl Sized> {
        self.answer.lock().unwrap()
    }

    /// From now on, answers with a partial success.
    pub fn answer_partial_success(&self, rejected: i64, message: &'static str) {
        *self.answer.lock().unwrap() = Some(Body::PartialSuccess(rejected, message));
    }

    /// From now on, answers with `body`, still with status 200.
    pub fn answer_with(&self, body: &'static str) {
        *self.answer.lock().unwrap() = Some(Body::Other(body));
    }

    /// What to set `OTEL_EXPORTER_OTLP_ENDPOINT` to.
    pub fn endpoint(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Every request so far, for any signal.
    pub fn exports(&self) -> Vec<Export> {
        self.requests.lock().unwrap().clone()
    }

    /// Every trace export so far, each with the identity of the service that sent it.
    pub fn resource_spans(&self) -> Vec<ResourceSpans> {
        self.exports()
            .iter()
            .filter(|export| export.path.ends_with("/v1/traces"))
            .flat_map(|export| {
                ExportTraceServiceRequest::decode(&export.body[..])
                    .unwrap()
                    .resource_spans
            })
            .collect()
    }

    /// Every metric export so far, each with the identity of the service that sent it.
    pub fn resource_metrics(&self) -> Vec<ResourceMetrics> {
        self.exports()
            .iter()
            .filter(|export| export.path.ends_with("/v1/metrics"))
            .flat_map(|export| {
                ExportMetricsServiceRequest::decode(&export.body[..])
                    .unwrap()
                    .resource_metrics
            })
            .collect()
    }

    pub fn metrics(&self) -> Vec<Metric> {
        self.resource_metrics()
            .into_iter()
            .flat_map(|resource| resource.scope_metrics)
            .flat_map(|scope| scope.metrics)
            .collect()
    }

    pub fn spans(&self) -> Vec<Span> {
        self.resource_spans()
            .into_iter()
            .flat_map(|resource| resource.scope_spans)
            .flat_map(|scope| scope.spans)
            .collect()
    }
}

/// Serves requests until the client closes the connection.
fn serve(connection: TcpStream, received: &Mutex<Vec<Export>>, answer: &Mutex<Answer>) {
    let mut reader = BufReader::new(connection);
    loop {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            // Zero bytes or an error mean that the client has gone.
            if !matches!(reader.read_line(&mut head), Ok(1..)) {
                return;
            }
        }
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .expect("an export should declare its length")
            .1
            .trim()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let path = head.split(' ').nth(1).unwrap().to_owned();
        let signal = path.clone();
        received.lock().unwrap().push(Export { path, head, body });

        let answer = *answer.lock().unwrap();
        // An empty body is a valid OTLP response, in which nothing was rejected.
        let body = answer.map_or_else(Vec::new, |body| encode(&signal, body));
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend(body);
        if reader.get_mut().write_all(&response).is_err() {
            return;
        }
    }
}

/// The body of a response of the signal at `path`.
fn encode(path: &str, body: Body) -> Vec<u8> {
    let (rejected, message) = match body {
        Body::PartialSuccess(rejected, message) => (rejected, message),
        Body::Other(body) => return body.into(),
    };
    let error_message = message.to_owned();
    if path.ends_with("/v1/traces") {
        ExportTraceServiceResponse {
            partial_success: Some(ExportTracePartialSuccess {
                rejected_spans: rejected,
                error_message,
            }),
        }
        .encode_to_vec()
    } else {
        ExportMetricsServiceResponse {
            partial_success: Some(ExportMetricsPartialSuccess {
                rejected_data_points: rejected,
                error_message,
            }),
        }
        .encode_to_vec()
    }
}

/// The value as text, whatever its type. `None` if there is no such attribute.
pub fn attribute(attributes: &[KeyValue], key: &str) -> Option<String> {
    let mut values = attributes.iter().filter(|attribute| attribute.key == key);
    let value = values.next()?;
    assert!(values.next().is_none(), "{key} is there twice");
    Some(match value.value.clone()?.value? {
        any_value::Value::StringValue(text) => text,
        any_value::Value::IntValue(number) => number.to_string(),
        other => panic!("{key}: {other:?}"),
    })
}
