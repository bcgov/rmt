use std::{
    ffi::OsString,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

const HTTP_HOST: &str = "HTTP_HOST";
const HTTP_PORT: &str = "HTTP_PORT";

/// Settings read once at startup.
#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub http_address: SocketAddr,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http_address: SocketAddr::from((Ipv4Addr::LOCALHOST, 8080)),
        }
    }
}

impl Config {
    /// Reads settings through `lookup`, which returns `None` for an absent variable.
    pub fn load(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, ConfigError> {
        let default = Self::default().http_address;
        let host = read(
            HTTP_HOST,
            lookup(HTTP_HOST),
            default.ip(),
            "must be an IPv4 or IPv6 address",
            parse_host,
        );
        let port = read(
            HTTP_PORT,
            lookup(HTTP_PORT),
            default.port(),
            "must be a whole number from 1 to 65535",
            parse_port,
        );

        match (host, port) {
            (Ok(host), Ok(port)) => Ok(Self {
                http_address: SocketAddr::new(host, port),
            }),
            (host, port) => Err(ConfigError(
                [host.err(), port.err()].into_iter().flatten().collect(),
            )),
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

/// Every invalid setting found. Never holds the rejected values, which may be secret.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError(Vec<InvalidSetting>);

#[derive(Debug, PartialEq, Eq)]
struct InvalidSetting {
    name: &'static str,
    expected: &'static str,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid configuration:")?;
        for InvalidSetting { name, expected } in &self.0 {
            write!(f, "\n  {name}: {expected}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, ffi::OsString};

    use super::Config;

    const HOST_ERROR: &str = "HTTP_HOST: must be an IPv4 or IPv6 address";
    const PORT_ERROR: &str = "HTTP_PORT: must be a whole number from 1 to 65535";

    fn load(variables: &[(&str, &str)]) -> Result<Config, String> {
        Config::load(|name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
        .map_err(|error| error.to_string())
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
                Err(format!("invalid configuration:\n  {HOST_ERROR}")),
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
                Err(format!("invalid configuration:\n  {PORT_ERROR}")),
                "{value:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_values_are_rejected() {
        use std::os::unix::ffi::OsStringExt;

        let error = Config::load(|_| Some(OsString::from_vec(vec![0xff]))).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("invalid configuration:\n  {HOST_ERROR}\n  {PORT_ERROR}")
        );
    }

    #[test]
    fn every_invalid_variable_is_reported() {
        assert_eq!(
            load(&[("HTTP_HOST", "localhost"), ("HTTP_PORT", "http")]),
            Err(format!(
                "invalid configuration:\n  {HOST_ERROR}\n  {PORT_ERROR}"
            ))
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
