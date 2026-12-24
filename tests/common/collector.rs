//! A fake OpenTelemetry collector, which accepts everything and keeps it for the test.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

use opentelemetry_proto::tonic::{
    collector::{metrics::v1::ExportMetricsServiceRequest, trace::v1::ExportTraceServiceRequest},
    common::v1::{KeyValue, any_value},
    metrics::v1::{Metric, ResourceMetrics},
    trace::v1::{ResourceSpans, Span},
};
use prost::Message;

pub struct Collector {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<Export>>>,
    /// Locked while no request is to be answered.
    answering: Arc<Mutex<()>>,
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
        let answering = Arc::new(Mutex::new(()));
        let gate = Arc::clone(&answering);
        thread::spawn(move || {
            for connection in listener.incoming() {
                let received = Arc::clone(&received);
                let gate = Arc::clone(&gate);
                thread::spawn(move || serve(connection.unwrap(), &received, &gate));
            }
        });
        Self {
            address,
            requests,
            answering,
        }
    }

    /// Answers no request until the result is dropped.
    pub fn stall(&self) -> MutexGuard<'_, ()> {
        self.answering.lock().unwrap()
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
fn serve(connection: TcpStream, received: &Mutex<Vec<Export>>, answering: &Mutex<()>) {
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
        received.lock().unwrap().push(Export { path, head, body });

        drop(answering.lock().unwrap());
        // An empty body is a valid OTLP response, in which nothing was rejected.
        let response = "HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\n\
                        Content-Length: 0\r\n\r\n";
        if reader.get_mut().write_all(response.as_bytes()).is_err() {
            return;
        }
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
