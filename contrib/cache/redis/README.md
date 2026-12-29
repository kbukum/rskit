# rskit-cache-redis

Redis adapter for `rskit-cache`. Register it explicitly with a `CacheRegistry`.

```rust,no_run
use rskit_cache::CacheRegistry;
use rskit_cache_redis::{Config, register};

# fn example() -> rskit_errors::AppResult<()> {
let mut registry = CacheRegistry::new();
register(&mut registry, Config::default())?;
# Ok(())
# }
```

Connections use TLS verified against the system trust store; set `tls.ca_file` (and `tls.cert_file`/`tls.key_file` for mutual TLS) for private certificates. Set `insecure = true` only for a trusted local server, because the password and data are then sent in clear text.
