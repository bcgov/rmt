use std::{
    ffi::OsString,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use tracing::Level;

const HTTP_HOST: &str = "HTTP_HOST";
const HTTP_PORT: &str = "HTTP_PORT";
const LOG_LEVEL: &str = "LOG_LEVEL";

/// Settings read once at startup.
#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub http_address: SocketAddr,
    pub log_level: Level,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http_address: SocketAddr::from((Ipv4Addr::LOCALHOST, 8080)),
            log_level: Level::INFO,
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

        let log_level = read(
            LOG_LEVEL,
            lookup(LOG_LEVEL),
            default.log_level,
            "must be error, warn, info, debug or trace",
            parse_level,
        );

        match (host, port, log_level) {
            (Ok(host), Ok(port), Ok(log_level)) => Ok(Self {
                http_address: SocketAddr::new(host, port),
                log_level,
            }),
            (host, port, log_level) => Err([host.err(), port.err(), log_level.err()]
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
    // `u16::from_str` also accepts a leading `+`.
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|port| *port != 0)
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

/// Never holds the rejected value, which may be secret.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidSetting {
    pub name: &'static str,
    pub expected: &'static str,
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, ffi::OsString};

    use tracing::Level;

    use super::{Config, InvalidSetting};

    const HOST_ERROR: &str = "HTTP_HOST: must be an IPv4 or IPv6 address";
    const PORT_ERROR: &str = "HTTP_PORT: must be a whole number from 1 to 65535";
    const LEVEL_ERROR: &str = "LOG_LEVEL: must be error, warn, info, debug or trace";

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

    #[cfg(unix)]
    #[test]
    fn non_unicode_values_are_rejected() {
        use std::os::unix::ffi::OsStringExt;

        let invalid = Config::load(|_| Some(OsString::from_vec(vec![0xff]))).unwrap_err();

        assert_eq!(describe(invalid), [HOST_ERROR, PORT_ERROR, LEVEL_ERROR]);
    }

    #[test]
    fn every_invalid_variable_is_reported() {
        assert_eq!(
            load(&[
                ("HTTP_HOST", "localhost"),
                ("HTTP_PORT", "http"),
                ("LOG_LEVEL", "INFO"),
            ]),
            Err([HOST_ERROR, PORT_ERROR, LEVEL_ERROR]
                .map(str::to_owned)
                .to_vec())
        );
    }

    #[test]
    fn env_example_lists_the_defaults() {
        let variables: Vec<(&str, &str)> = include_str!("../.env.example")
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| line.split_once('=').expect("line should be KEY=value"))
            .collect();

        let requested = RefCell::new(Vec::new());
        Config::load(|name| {
            requested.borrow_mut().push(name.to_owned());
            None
        })
        .unwrap();
        let mut requested = requested.into_inner();
        requested.sort_unstable();
        let mut listed: Vec<&str> = variables.iter().map(|(name, _)| *name).collect();
        listed.sort_unstable();
        assert_eq!(listed, requested);
        assert_eq!(load(&variables), Ok(Config::default()));
    }
}
