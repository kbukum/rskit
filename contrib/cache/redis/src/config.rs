use std::fmt;
use std::time::Duration;

use redis::{
    ClientTlsConfig, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo, TlsCertificates,
};
use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_security::{TlsConfig, TlsVersion};
use rskit_util::SecretString;
use serde::{Deserialize, Serialize};

/// Redis connection and pool configuration.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "RawConfig", into = "WireConfig")]
pub struct Config {
    /// Redis server hostname or IP address.
    pub host: String,
    /// Redis server port.
    pub port: u16,
    /// Optional password for Redis AUTH.
    pub password: Option<SecretString>,
    /// Redis database index.
    pub database: u8,
    /// Timeout for establishing a connection.
    #[serde(with = "duration_seconds")]
    pub connect_timeout: Duration,
    /// Timeout applied to each individual Redis command (get/set/delete/exists).
    ///
    /// Bounds every remote call so a stalled connection cannot hang a caller indefinitely.
    #[serde(with = "duration_seconds")]
    pub operation_timeout: Duration,
    /// Optional prefix prepended to every key.
    pub key_prefix: Option<String>,
    /// TLS trust and client identity. Peers are verified against the system trust store unless `ca_file` is set.
    pub tls: TlsConfig,
    /// Connect without TLS, sending the password and data in clear text. Only for trusted networks and local development.
    pub insecure: bool,
}

/// Raw deserialization shape reconciling the shared `addr`/`db` keys with the
/// typed `host`/`port`/`database` representation. Supplying both `addr` and
/// `host`/`port` is rejected as an ambiguous alias.
#[derive(Deserialize)]
struct RawConfig {
    /// Combined `host:port` address.
    addr: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    password: Option<SecretString>,
    #[serde(default, alias = "db")]
    database: u8,
    #[serde(default = "default_connect_timeout", with = "duration_seconds")]
    connect_timeout: Duration,
    #[serde(default = "default_operation_timeout", with = "duration_seconds")]
    operation_timeout: Duration,
    key_prefix: Option<String>,
    #[serde(default)]
    tls: TlsConfig,
    #[serde(default)]
    insecure: bool,
}

impl TryFrom<RawConfig> for Config {
    type Error = String;

    fn try_from(raw: RawConfig) -> Result<Self, Self::Error> {
        let (host, port) = match raw.addr {
            Some(addr) => {
                if raw.host.is_some() || raw.port.is_some() {
                    return Err(
                        "redis config: specify either `addr` or `host`/`port`, not both".to_owned(),
                    );
                }
                parse_addr(&addr)?
            }
            None => (
                raw.host.unwrap_or_else(default_host),
                raw.port.unwrap_or_else(default_port),
            ),
        };
        Ok(Self {
            host,
            port,
            password: raw.password,
            database: raw.database,
            connect_timeout: raw.connect_timeout,
            operation_timeout: raw.operation_timeout,
            key_prefix: raw.key_prefix,
            tls: raw.tls,
            insecure: raw.insecure,
        })
    }
}

/// Serialize-only wire shape emitting the `addr`/`db` keys of the public
/// configuration contract, rather than the internal `host`/`port`/`database` fields.
#[derive(Serialize)]
struct WireConfig {
    /// Combined `host:port` address.
    addr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<SecretString>,
    /// Redis database index.
    db: u8,
    #[serde(with = "duration_seconds")]
    connect_timeout: Duration,
    #[serde(with = "duration_seconds")]
    operation_timeout: Duration,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_prefix: Option<String>,
    #[serde(skip_serializing_if = "is_default_tls")]
    tls: TlsConfig,
    insecure: bool,
}

fn is_default_tls(tls: &TlsConfig) -> bool {
    !tls.is_enabled()
}

impl From<Config> for WireConfig {
    fn from(config: Config) -> Self {
        Self {
            addr: if config.host.contains(':') {
                format!("[{}]:{}", config.host, config.port)
            } else {
                format!("{}:{}", config.host, config.port)
            },
            password: config.password,
            db: config.database,
            connect_timeout: config.connect_timeout,
            operation_timeout: config.operation_timeout,
            key_prefix: config.key_prefix,
            tls: config.tls,
            insecure: config.insecure,
        }
    }
}

fn parse_addr(addr: &str) -> Result<(String, u16), String> {
    let (host, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| format!("redis config: `addr` must be `host:port`, got {addr:?}"))?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty() {
        return Err(format!(
            "redis config: `addr` host must not be empty, got {addr:?}"
        ));
    }
    let port = port
        .parse::<u16>()
        .map_err(|error| format!("redis config: invalid `addr` port in {addr:?}: {error}"))?;
    Ok((host.to_owned(), port))
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("database", &self.database)
            .field("connect_timeout", &self.connect_timeout)
            .field("operation_timeout", &self.operation_timeout)
            .field("key_prefix", &self.key_prefix)
            .field("tls", &self.tls)
            .field("insecure", &self.insecure)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            password: None,
            database: 0,
            connect_timeout: default_connect_timeout(),
            operation_timeout: default_operation_timeout(),
            key_prefix: None,
            tls: TlsConfig::default(),
            insecure: false,
        }
    }
}

impl Config {
    /// Build the client for the configured transport: verified TLS unless `insecure`.
    pub(crate) fn client(&self) -> AppResult<redis::Client> {
        // Rejects names neither DNS nor TLS could use, such as ones containing spaces or a scheme.
        rustls::pki_types::ServerName::try_from(self.host.as_str()).map_err(|error| {
            AppError::invalid_input("host", format!("invalid redis host {:?}", self.host))
                .with_cause(error)
        })?;
        let mut settings = RedisConnectionInfo::default().set_db(i64::from(self.database));
        if let Some(password) = &self.password {
            settings = settings.set_password(password.expose());
        }
        let addr = if self.insecure {
            if self.tls.is_enabled() {
                return Err(AppError::invalid_input(
                    "tls",
                    "TLS settings conflict with insecure = true",
                ));
            }
            ConnectionAddr::Tcp(self.host.clone(), self.port)
        } else {
            ConnectionAddr::TcpTls {
                host: self.host.clone(),
                port: self.port,
                insecure: false,
                tls_params: None,
            }
        };
        let info = addr
            .into_connection_info()
            .map_err(invalid_client)?
            .set_redis_settings(settings);
        if self.insecure {
            return redis::Client::open(info).map_err(invalid_client);
        }
        let certificates = self.certificates()?;
        // Another adapter may already have installed a provider; either one is acceptable.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        redis::Client::build_with_tls(info, certificates).map_err(invalid_client)
    }

    fn certificates(&self) -> AppResult<TlsCertificates> {
        let tls = &self.tls;
        tls.validate()?;
        if tls.skip_verify || tls.server_name.is_some() || tls.min_version != TlsVersion::default()
        {
            return Err(AppError::invalid_input(
                "tls",
                "the redis adapter supports only ca_file, cert_file, and key_file",
            ));
        }
        let read = |path: &str| {
            std::fs::read(path).map_err(|error| {
                AppError::invalid_input("tls", format!("failed to read {path:?}")).with_cause(error)
            })
        };
        let client_tls = match (&tls.cert_file, &tls.key_file) {
            (Some(cert), Some(key)) => Some(ClientTlsConfig {
                client_cert: read(cert)?,
                client_key: read(key)?,
            }),
            _ => None,
        };
        let root_cert = tls.ca_file.as_deref().map(read).transpose()?;
        Ok(TlsCertificates {
            client_tls,
            root_cert,
        })
    }
}

fn invalid_client(error: redis::RedisError) -> AppError {
    AppError::new(
        ErrorCode::InvalidInput,
        "invalid redis client configuration",
    )
    .with_cause(error)
}

fn default_host() -> String {
    "127.0.0.1".to_owned()
}

fn default_port() -> u16 {
    6379
}

fn default_connect_timeout() -> Duration {
    Duration::from_secs(5)
}

fn default_operation_timeout() -> Duration {
    Duration::from_secs(5)
}

mod duration_seconds {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        u64::deserialize(deserializer).map(Duration::from_secs)
    }

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u64(duration.as_secs())
    }
}
