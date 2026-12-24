use std::{
    ffi::OsString,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::RangeInclusive,
    time::Duration,
};

use axum::http::Uri;
use tracing::Level;

use crate::telemetry;

const HTTP_HOST: &str = "HTTP_HOST";
const HTTP_PORT: &str = "HTTP_PORT";
const HTTP_REQUEST_TIMEOUT_MS: &str = "HTTP_REQUEST_TIMEOUT_MS";
const HTTP_REQUEST_BODY_LIMIT_BYTES: &str = "HTTP_REQUEST_BODY_LIMIT_BYTES";
const HTTP_SHUTDOWN_DELAY_MS: &str = "HTTP_SHUTDOWN_DELAY_MS";
const HTTP_SHUTDOWN_TIMEOUT_MS: &str = "HTTP_SHUTDOWN_TIMEOUT_MS";
const LOG_LEVEL: &str = "LOG_LEVEL";
const OTEL_EXPORTER_OTLP_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// Settings read once at startup.
#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub http_address: SocketAddr,
    /// See "Request timeout" in `GLOSSARY.md`.
    pub request_timeout: Duration,
    /// In bytes. See "Request body limit" in `GLOSSARY.md`.
    pub request_body_limit: usize,
    /// See "Shutdown delay" in `GLOSSARY.md`.
    pub shutdown_delay: Duration,
    /// See "Shutdown timeout" in `GLOSSARY.md`.
    pub shutdown_timeout: Duration,
    pub log_level: Level,
    /// The base address of the collector. Without it, telemetry is off.
    pub otlp_endpoint: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http_address: SocketAddr::from((Ipv4Addr::LOCALHOST, 8080)),
            request_timeout: Duration::from_secs(10),
            request_body_limit: 1024 * 1024,
            shutdown_delay: Duration::ZERO,
            shutdown_timeout: Duration::from_secs(20),
            log_level: Level::INFO,
            otlp_endpoint: None,
        }
    }
}

impl Config {
    /// Reads settings through `lookup`, which returns `None` for an absent variable.
    /// Fails with every invalid setting found.
    pub fn load(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, Vec<InvalidSetting>> {
        let default = Self::default();
        let host = read(
            HTTP_HOST,
            lookup(HTTP_HOST),
            default.http_address.ip(),
            "must be an IPv4 or IPv6 address",
            parse_host,
        );
        let port = read(
            HTTP_PORT,
            lookup(HTTP_PORT),
            default.http_address.port(),
            "must be a whole number from 1 to 65535",
            parse_port,
        );
        let request_timeout = read(
            HTTP_REQUEST_TIMEOUT_MS,
            lookup(HTTP_REQUEST_TIMEOUT_MS),
            default.request_timeout,
            "must be a whole number from 1 to 3600000",
            parse_timeout,
        );
        let request_body_limit = read(
            HTTP_REQUEST_BODY_LIMIT_BYTES,
            lookup(HTTP_REQUEST_BODY_LIMIT_BYTES),
            default.request_body_limit,
            "must be a whole number from 1 to 1073741824",
            parse_request_body_limit,
        );
        let shutdown_delay = read(
            HTTP_SHUTDOWN_DELAY_MS,
            lookup(HTTP_SHUTDOWN_DELAY_MS),
            default.shutdown_delay,
            "must be a whole number from 0 to 3600000",
            parse_shutdown_delay,
        );
        let shutdown_timeout = read(
            HTTP_SHUTDOWN_TIMEOUT_MS,
            lookup(HTTP_SHUTDOWN_TIMEOUT_MS),
            default.shutdown_timeout,
            "must be a whole number from 1 to 3600000",
            parse_timeout,
        );
        let log_level = read(
            LOG_LEVEL,
            lookup(LOG_LEVEL),
            default.log_level,
            "must be error, warn, info, debug or trace",
            parse_level,
        );
        let otlp_endpoint = read(
            OTEL_EXPORTER_OTLP_ENDPOINT,
            lookup(OTEL_EXPORTER_OTLP_ENDPOINT),
            default.otlp_endpoint,
            "must be http://host[:port][/path], without credentials, a query or a fragment",
            |value| parse_endpoint(value).map(Some),
        );

        match (
            host,
            port,
            request_timeout,
            request_body_limit,
            shutdown_delay,
            shutdown_timeout,
            log_level,
            otlp_endpoint,
        ) {
            (
                Ok(host),
                Ok(port),
                Ok(request_timeout),
                Ok(request_body_limit),
                Ok(shutdown_delay),
                Ok(shutdown_timeout),
                Ok(log_level),
                Ok(otlp_endpoint),
            ) => Ok(Self {
                http_address: SocketAddr::new(host, port),
                request_timeout,
                request_body_limit,
                shutdown_delay,
                shutdown_timeout,
                log_level,
                otlp_endpoint,
            }),
            (
                host,
                port,
                request_timeout,
                request_body_limit,
                shutdown_delay,
                shutdown_timeout,
                log_level,
                otlp_endpoint,
            ) => Err([
                host.err(),
                port.err(),
                request_timeout.err(),
                request_body_limit.err(),
                shutdown_delay.err(),
                shutdown_timeout.err(),
                log_level.err(),
                otlp_endpoint.err(),
            ]
            .into_iter()
            .flatten()
            .collect()),
        }
    }
}

/// Only an absent variable gets the default: an empty one is invalid.
fn read<T>(
    name: &'static str,
    value: Option<OsString>,
    default: T,
    expected: &'static str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T, InvalidSetting> {
    let Some(value) = value else {
        return Ok(default);
    };
    value
        .to_str()
        .and_then(parse)
        .ok_or(InvalidSetting { name, expected })
}

fn parse_host(value: &str) -> Option<IpAddr> {
    value.parse().ok()
}

fn parse_port(value: &str) -> Option<u16> {
    parse_whole_number(value, 1..=65_535)?.try_into().ok()
}

fn parse_timeout(value: &str) -> Option<Duration> {
    parse_whole_number(value, 1..=3_600_000).map(Duration::from_millis)
}

fn parse_shutdown_delay(value: &str) -> Option<Duration> {
    parse_whole_number(value, 0..=3_600_000).map(Duration::from_millis)
}

fn parse_request_body_limit(value: &str) -> Option<usize> {
    parse_whole_number(value, 1..=1_073_741_824)?
        .try_into()
        .ok()
}

fn parse_whole_number(value: &str, valid: RangeInclusive<u64>) -> Option<u64> {
    // `u64::from_str` also accepts a leading `+`.
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|number| valid.contains(number))
}

fn parse_level(value: &str) -> Option<Level> {
    // `Level::from_str` also accepts other cases and numbers.
    match value {
        "error" => Some(Level::ERROR),
        "warn" => Some(Level::WARN),
        "info" => Some(Level::INFO),
        "debug" => Some(Level::DEBUG),
        "trace" => Some(Level::TRACE),
        _ => None,
    }
}

fn parse_endpoint(value: &str) -> Option<String> {
    let rest = value.strip_prefix("http://")?;
    // `Uri` accepts a query and characters outside ASCII, and drops a fragment without an error.
    if value.contains(['?', '#']) || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    // The longest URL that the exporters will use, because a URL has a maximum length.
    telemetry::metrics_url(value).parse::<Uri>().ok()?;
    let authority = rest.split('/').next()?;
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (address, port) = rest.split_once(']')?;
            address.parse::<Ipv6Addr>().ok()?;
            let port = match port {
                "" => None,
                port => Some(port.strip_prefix(':')?),
            };
            (None, port)
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (Some(host), Some(port)),
            None => (Some(authority), None),
        },
    };
    // Also rejects credentials, because `@` is not part of a name.
    let valid_host = host.is_none_or(|host| {
        !host.is_empty()
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    });
    let valid_port = port.is_none_or(|port| parse_port(port).is_some());
    (valid_host && valid_port).then(|| value.to_owned())
}

/// Never holds the rejected value, which may be secret.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidSetting {
    pub name: &'static str,
    pub expected: &'static str,
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, ffi::OsString, time::Duration};

    use tracing::Level;

    use super::{Config, InvalidSetting};

    const HOST_ERROR: &str = "HTTP_HOST: must be an IPv4 or IPv6 address";
    const PORT_ERROR: &str = "HTTP_PORT: must be a whole number from 1 to 65535";
    const TIMEOUT_ERROR: &str = "HTTP_REQUEST_TIMEOUT_MS: must be a whole number from 1 to 3600000";
    const BODY_LIMIT_ERROR: &str =
        "HTTP_REQUEST_BODY_LIMIT_BYTES: must be a whole number from 1 to 1073741824";
    const SHUTDOWN_DELAY_ERROR: &str =
        "HTTP_SHUTDOWN_DELAY_MS: must be a whole number from 0 to 3600000";
    const SHUTDOWN_TIMEOUT_ERROR: &str =
        "HTTP_SHUTDOWN_TIMEOUT_MS: must be a whole number from 1 to 3600000";
    const LEVEL_ERROR: &str = "LOG_LEVEL: must be error, warn, info, debug or trace";
    const ENDPOINT_ERROR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT: must be http://host[:port][/path], \
                                  without credentials, a query or a fragment";

    fn load(variables: &[(&str, &str)]) -> Result<Config, Vec<String>> {
        Config::load(|name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
        .map_err(describe)
    }

    fn describe(invalid: Vec<InvalidSetting>) -> Vec<String> {
        invalid
            .iter()
            .map(|setting| format!("{}: {}", setting.name, setting.expected))
            .collect()
    }

    fn address(variables: &[(&str, &str)]) -> String {
        load(variables).unwrap().http_address.to_string()
    }

    #[test]
    fn absent_variables_use_defaults() {
        assert_eq!(address(&[]), "127.0.0.1:8080");
    }

    #[test]
    fn variables_override_defaults_independently() {
        assert_eq!(address(&[("HTTP_HOST", "0.0.0.0")]), "0.0.0.0:8080");
        assert_eq!(address(&[("HTTP_PORT", "9000")]), "127.0.0.1:9000");
    }

    #[test]
    fn host_accepts_ipv6() {
        assert_eq!(address(&[("HTTP_HOST", "::1")]), "[::1]:8080");
    }

    #[test]
    fn port_accepts_its_limits() {
        assert_eq!(address(&[("HTTP_PORT", "1")]), "127.0.0.1:1");
        assert_eq!(address(&[("HTTP_PORT", "65535")]), "127.0.0.1:65535");
    }

    #[test]
    fn invalid_hosts_are_rejected() {
        for value in ["", " ", "localhost", " 127.0.0.1", "127.0.0.1:80", "[::1]"] {
            assert_eq!(
                load(&[("HTTP_HOST", value)]),
                Err(vec![HOST_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn invalid_ports_are_rejected() {
        for value in [
            "", "0", "65536", "-1", "+80", "80.0", "http", " 8080", "8080 ",
        ] {
            assert_eq!(
                load(&[("HTTP_PORT", value)]),
                Err(vec![PORT_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn request_timeout_defaults_to_ten_seconds_and_accepts_its_limits() {
        let timeout = |variables: &[(&str, &str)]| load(variables).unwrap().request_timeout;

        assert_eq!(timeout(&[]), Duration::from_secs(10));
        for (value, expected) in [
            ("1", Duration::from_millis(1)),
            ("3600000", Duration::from_secs(60 * 60)),
        ] {
            assert_eq!(timeout(&[("HTTP_REQUEST_TIMEOUT_MS", value)]), expected);
        }
    }

    #[test]
    fn invalid_request_timeouts_are_rejected() {
        for value in [
            "",
            "0",
            "3600001",
            "99999999999999999999",
            "-1",
            "+80",
            "80.0",
            "10s",
            " 80",
            "80 ",
        ] {
            assert_eq!(
                load(&[("HTTP_REQUEST_TIMEOUT_MS", value)]),
                Err(vec![TIMEOUT_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn request_body_limit_defaults_to_one_mebibyte_and_accepts_its_limits() {
        let limit = |variables: &[(&str, &str)]| load(variables).unwrap().request_body_limit;

        assert_eq!(limit(&[]), 1_048_576);
        for (value, expected) in [("1", 1), ("1073741824", 1_073_741_824)] {
            assert_eq!(limit(&[("HTTP_REQUEST_BODY_LIMIT_BYTES", value)]), expected);
        }
    }

    #[test]
    fn invalid_request_body_limits_are_rejected() {
        for value in [
            "",
            "0",
            "1073741825",
            "99999999999999999999",
            "-1",
            "+80",
            "80.0",
            "1MB",
            " 80",
            "80 ",
        ] {
            assert_eq!(
                load(&[("HTTP_REQUEST_BODY_LIMIT_BYTES", value)]),
                Err(vec![BODY_LIMIT_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn shutdown_delay_defaults_to_zero_and_accepts_its_limits() {
        let delay = |variables: &[(&str, &str)]| load(variables).unwrap().shutdown_delay;

        assert_eq!(delay(&[]), Duration::ZERO);
        for (value, expected) in [
            ("0", Duration::ZERO),
            ("1", Duration::from_millis(1)),
            ("3600000", Duration::from_secs(60 * 60)),
        ] {
            assert_eq!(delay(&[("HTTP_SHUTDOWN_DELAY_MS", value)]), expected);
        }
    }

    #[test]
    fn invalid_shutdown_delays_are_rejected() {
        for value in [
            "",
            "3600001",
            "99999999999999999999",
            "-1",
            "-0",
            "+80",
            "80.0",
            "5s",
            " 80",
            "80 ",
        ] {
            assert_eq!(
                load(&[("HTTP_SHUTDOWN_DELAY_MS", value)]),
                Err(vec![SHUTDOWN_DELAY_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn shutdown_timeout_defaults_to_twenty_seconds_and_accepts_its_limits() {
        let timeout = |variables: &[(&str, &str)]| load(variables).unwrap().shutdown_timeout;

        assert_eq!(timeout(&[]), Duration::from_secs(20));
        for (value, expected) in [
            ("1", Duration::from_millis(1)),
            ("3600000", Duration::from_secs(60 * 60)),
        ] {
            assert_eq!(timeout(&[("HTTP_SHUTDOWN_TIMEOUT_MS", value)]), expected);
        }
    }

    #[test]
    fn invalid_shutdown_timeouts_are_rejected() {
        for value in [
            "",
            "0",
            "3600001",
            "99999999999999999999",
            "-1",
            "+80",
            "80.0",
            "20s",
            " 80",
            "80 ",
        ] {
            assert_eq!(
                load(&[("HTTP_SHUTDOWN_TIMEOUT_MS", value)]),
                Err(vec![SHUTDOWN_TIMEOUT_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn log_level_defaults_to_info_and_accepts_every_level() {
        assert_eq!(load(&[]).unwrap().log_level, Level::INFO);
        for (value, level) in [
            ("error", Level::ERROR),
            ("warn", Level::WARN),
            ("info", Level::INFO),
            ("debug", Level::DEBUG),
            ("trace", Level::TRACE),
        ] {
            assert_eq!(load(&[("LOG_LEVEL", value)]).unwrap().log_level, level);
        }
    }

    #[test]
    fn invalid_log_levels_are_rejected() {
        for value in ["", " info", "info ", "INFO", "Info", "off", "3", "rmt=info"] {
            assert_eq!(
                load(&[("LOG_LEVEL", value)]),
                Err(vec![LEVEL_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[test]
    fn otlp_endpoint_is_absent_by_default_and_accepts_names_addresses_ports_and_paths() {
        let endpoint = |variables: &[(&str, &str)]| load(variables).unwrap().otlp_endpoint;

        assert_eq!(endpoint(&[]), None);
        for value in [
            "http://collector",
            "http://collector:4318",
            "http://otel_collector.monitoring.svc.cluster.local:4318",
            "http://127.0.0.1:4318",
            "http://[::1]:4318",
            "http://[::1]",
            "http://collector:4318/",
            "http://collector:4318/some/path",
            "http://collector:4318/team@home",
        ] {
            assert_eq!(
                endpoint(&[("OTEL_EXPORTER_OTLP_ENDPOINT", value)]).as_deref(),
                Some(value)
            );
        }
    }

    #[test]
    fn invalid_otlp_endpoints_are_rejected() {
        for value in [
            "",
            " ",
            " http://collector:4318",
            "http://collector:4318 ",
            "http://collector:4318\n",
            "collector:4318",
            "collector",
            "/v1/traces",
            "https://collector:4318",
            "grpc://collector:4317",
            "http:/collector",
            "http://",
            "http:///path",
            "http://:4318",
            "http://collector:",
            "http://collector:0",
            "http://collector:65536",
            "http://collector:+80",
            "http://collector:port",
            "http://collector:4318:4318",
            "http://user:secret@collector:4318",
            "http://user@collector",
            "http://@collector",
            "http://collector:4318?token=secret",
            "http://collector:4318/path?",
            "http://collector:4318#fragment",
            "http://collector:4318/path#",
            "http://col lector",
            "http://collector/a path",
            "http://collector/path\u{a0}",
            "http://collector/\u{e9}",
            "http://coll%65ctor",
            "http://collector,other",
            "http://::1",
            "http://[::1",
            "http://[collector]:4318",
            "http://[127.0.0.1]:4318",
            "http://[::1]4318",
        ] {
            assert_eq!(
                load(&[("OTEL_EXPORTER_OTLP_ENDPOINT", value)]),
                Err(vec![ENDPOINT_ERROR.to_owned()]),
                "{value:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_values_are_rejected() {
        use std::os::unix::ffi::OsStringExt;

        let invalid = Config::load(|_| Some(OsString::from_vec(vec![0xff]))).unwrap_err();

        assert_eq!(
            describe(invalid),
            [
                HOST_ERROR,
                PORT_ERROR,
                TIMEOUT_ERROR,
                BODY_LIMIT_ERROR,
                SHUTDOWN_DELAY_ERROR,
                SHUTDOWN_TIMEOUT_ERROR,
                LEVEL_ERROR,
                ENDPOINT_ERROR
            ]
        );
    }

    #[test]
    fn every_invalid_variable_is_reported() {
        assert_eq!(
            load(&[
                ("HTTP_HOST", "localhost"),
                ("HTTP_PORT", "http"),
                ("HTTP_REQUEST_TIMEOUT_MS", "10s"),
                ("HTTP_REQUEST_BODY_LIMIT_BYTES", "1MB"),
                ("HTTP_SHUTDOWN_DELAY_MS", "5s"),
                ("HTTP_SHUTDOWN_TIMEOUT_MS", "20s"),
                ("LOG_LEVEL", "INFO"),
                ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector:4318"),
            ]),
            Err([
                HOST_ERROR,
                PORT_ERROR,
                TIMEOUT_ERROR,
                BODY_LIMIT_ERROR,
                SHUTDOWN_DELAY_ERROR,
                SHUTDOWN_TIMEOUT_ERROR,
                LEVEL_ERROR,
                ENDPOINT_ERROR
            ]
            .map(str::to_owned)
            .to_vec())
        );
    }

    /// The name of every setting, sorted.
    fn requested_names() -> Vec<String> {
        let requested = RefCell::new(Vec::new());
        Config::load(|name| {
            requested.borrow_mut().push(name.to_owned());
            None
        })
        .unwrap();
        let mut requested = requested.into_inner();
        requested.sort_unstable();
        requested
    }

    #[test]
    fn env_example_lists_the_defaults() {
        // A setting without a default is commented out, with no space after the `#`.
        let (without_default, variables): (Vec<_>, Vec<_>) = include_str!("../.env.example")
            .lines()
            .filter(|line| !line.is_empty() && *line != "#" && !line.starts_with("# "))
            .map(|line| line.split_once('=').expect("line should be KEY=value"))
            .partition(|(name, _)| name.starts_with('#'));
        let without_default: Vec<(&str, &str)> = without_default
            .into_iter()
            .map(|(name, value)| (&name[1..], value))
            .collect();

        let mut listed: Vec<&str> = variables
            .iter()
            .chain(&without_default)
            .map(|(name, _)| *name)
            .collect();
        listed.sort_unstable();
        assert_eq!(listed, requested_names());
        assert_eq!(load(&variables), Ok(Config::default()));
        for setting in without_default {
            assert_ne!(load(&[setting]).unwrap(), Config::default(), "{setting:?}");
        }
    }

    #[test]
    fn compose_file_passes_on_every_setting() {
        let lines: Vec<&str> = include_str!("../compose.yaml")
            .lines()
            .map(str::trim)
            .collect();

        for name in requested_names() {
            // The container must listen on every address, whatever the developer's settings say.
            let entry = match name.as_str() {
                "HTTP_HOST" => "- HTTP_HOST=0.0.0.0".to_owned(),
                _ => format!("- {name}"),
            };
            assert!(lines.contains(&entry.as_str()), "{entry:?} is missing");
        }
    }
}
