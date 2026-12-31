# Changelog

Notable changes, following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **encryption**: `new_key_material_encryptor` and `from_key_material` derive message keys from random key material (32 bytes or more, such as mounted key files) with HKDF-SHA256 in envelope version 2, so operations take microseconds instead of tens of milliseconds. Passphrase and key-material ciphertexts never open each other, and the format matches gokit through shared test vectors.
- **bench**: async semantic-similarity and LLM-judge metrics with bounded provider calls, validated results, and scoring provenance.
- **llm**: a canonical token-counting contract, heuristic default, and opt-in tiktoken/HuggingFace adapters.
- **bench**: token-usage metrics and explicit optimization direction for meaningful run comparisons.
- **testutil**: reusable HTTP request capture and deterministic embedding/LLM provider doubles.
- **errors**: preserve boxed error causes.

### Changed

- **Breaking (bench)**: `Metric::compute` and `Suite::compute` now return `AppResult`.
- **Breaking (bench)**: `RunProvenance` adds judge provenance and becomes non-exhaustive; construct from `Default` and use open patterns.
- **tooling**: module layers move from `domains.toml` into Toven `[groups.*]`, which now enforce the allowed layer dependencies. Every `make` gate runs through Toven with `C=`/`W=`/`G=` selection and `make check-<group>`; `make test` runs nextest, `test-nextest` is removed, and `make test-default` plus `make test-affected` cover the default-features build.
- **Breaking (deps)**: workspace dependencies move to their latest majors, including `rmcp` 3.9 (re-exported through `rskit-mcp` conversions), OpenTelemetry 0.33 with `tracing-opentelemetry` 0.34, `jsonwebtoken` 11, `jsonschema` 0.60, `validator` 0.21, `argon2` 0.6, `aes-gcm`/`chacha20poly1305` 0.11 and `async-nats` 0.52. OTLP export uses the `tls-ring` feature. `rand`, `base64`, `parking_lot` and `tower-http` stay on the lines the runtime stack shares, so each resolves to one copy.
- **Breaking (process)**: `ProcessSpec` gains `env_remove` for dropping inherited variables; struct literals must set it.
- **Breaking (process)**: `OutputObserver::with_stdout_bytes` and `with_stderr_bytes` take async sinks returning `AppResult<()>`; persistent byte callbacks also return `AppResult<()>`. Delivery applies backpressure and propagates failures, including during readiness. Incomplete observed output after the post-exit grace period returns a timeout error instead of silent output loss, for async and persistent processes.

### Fixed

- **messaging-kafka**: `flush` runs on a blocking thread instead of stalling the async runtime for up to its timeout.
- **Breaking (agent)**: a run that stops mid-batch gives every skipped tool call an error result, window and truncation trimming never keep a tool result without its call, and history is compacted before every model call, including the first. The ignored `AgentConfig::tool_concurrency` field is removed.
- **Breaking (messaging-rabbitmq)**: subscribers bind their queues to a named exchange, which previously delivered nothing. Publishes are mandatory and broker-confirmed, so unroutable or unaccepted messages are errors instead of silent loss; closed channels are replaced, messages are persistent with durable queues, and received topics no longer carry `queue_prefix`.
- **Breaking (messaging)**: serialized `DeadLetterEnvelope`s keep the original payload, so dead letters can be replayed instead of losing the message once the source is acknowledged. The envelope is now deserializable, serializing it requires a serializable payload, and `Debug` omits the payload.
- **messaging**: `ManagedConsumer` and `ConsumerRunner` start and stop through one record of their loop, so concurrent starts cannot orphan a task, a loop that died no longer reads as running, and receive backoff stops on cancellation.
- **Breaking (worker)**: `Pool::shutdown` cancels running tasks' tokens, a task cancelled while queued completes as `Cancelled` without running, and emitted events are published before the final result. The unused `PoolConfig::dispatch`, `DispatchStrategy` and `RoundRobinDispatcher` are removed; old `dispatch` keys are ignored.
- **Breaking (storage-s3, storage-gcs)**: `list` follows every result page up to the limit and returns keys without the configured prefix, so they can be passed back to the store. S3 errors are classified by HTTP status, so only a missing object reads as `NotFound`. `rskit_storage::unprefixed_key` reverses `prefixed_key`.
- **Breaking (agent)**: `Agent::stream` yields `AppResult<AgentEvent>` and ends a failed run with the error instead of an `Aborted` completion. Human approval runs once and counts against the wall-clock budget rather than the tool timeout, and only tools hinted `idempotentHint` are retried. `Registry::prepare` returns a `PreparedCall` that separates approval from invocation, and `with_annotations` sets tool hints.
- **Breaking (tool)**: `call_batch` returns one result per call and, with `fail_fast`, aborts calls in flight instead of leaving them running detached; unfinished calls report `Cancelled`. Dropping the batch aborts its calls.
- **Breaking (stateful)**: expiry sweeps recheck activity after in-flight writes, so a concurrent append is no longer discarded, and writes to a closed accumulator (including handles held across `Manager::close`) fail with `Conflict` instead of landing in a released store.
- **messaging (nats, rabbitmq)**: closing a consumer no longer underflows the forwarding-task count, so `recv` reports a closed stream instead of waiting; the task-owning buffer is now the shared `rskit_messaging::DeliveryBuffer`, and `close` waits for its tasks.
- **messaging (kafka, nats, rabbitmq)**: message headers are now published and received instead of being dropped, so `message-id` deduplication works across brokers.
- **Breaking (messaging)**: `BatchProducer` keeps a batch that fails to send and retries it in order instead of losing it, rejects sends after `close`, returns the flush error from `send` only while a full buffer cannot be flushed, and flushes on drop. A failed `close` keeps the messages and can be retried.
- **messaging**: deduplication remembers a `message-id` only after it is handled successfully, so a failed or cancelled message is processed again on redelivery, and a concurrent duplicate waits for the outcome instead of being acknowledged early.
- **discovery**: the built-in `static` provider no longer panics on a current-thread runtime or outside one; `InMemoryDiscovery::with_instances` seeds a registry synchronously.
- **Breaking (component, bootstrap)**: cancelled startup fails with `Cancelled` instead of returning success, interrupted or panicked components are stopped, started ones are rolled back, and the caller's token is no longer cancelled by a failure. A failure also stops dispatching further components, and `start_all_concurrent` now rejects components that are already starting or stopping. A shutdown request during app startup rolls startup back.
- **Breaking (bootstrap)**: `SIGTERM` now shuts apps down gracefully like `SIGINT`, including during startup, and `stop` cancels the shutdown token. `run_task` waits up to the graceful timeout for the task to finish after shutdown is requested instead of dropping it at once, and returns a timeout error if it does not.
- **Breaking (resilience, httpclient)**: with a resilience policy, `408`, `429` and `5xx` responses are failures that are retried and trip the breaker, and only idempotent requests are retried (`Request::idempotent` marks safe `POST`s). `Request` gains `idempotent`. `Policy` shares one retry loop with `RetryPolicy`, so its `max_elapsed_time` now applies, and that budget no longer cancels a first attempt. HTTP statuses map through `AppError::from_http_status`: `502`, `503` and `504` are retryable upstream errors instead of `Internal`, and other `4xx` are non-retryable client errors; this also applies to inference server errors and OpenAI embeddings, which no longer stack a second retry policy.
- **Breaking (resilience)**: a cancelled half-open probe frees its slot instead of wedging the circuit breaker, results from calls admitted before a state change are ignored, and client errors (not found, invalid input, unauthorized, and similar) and cancellations no longer trip it. `CbConfig` gains `failure_if` to override which errors count.
- **Breaking (server)**: the gRPC server serves every added service instead of only the last one, and `start` fails on bind, TLS, reflection, or duplicate-name errors instead of reporting success. TLS no longer panics when several rustls providers are compiled.
- **Breaking (logging)**: `init_logging*` installs the process-wide subscriber instead of a thread-local default, so events from other threads and tasks are no longer lost. A second install is an error, `init_logging_env` returns a `Result`, the guard only flushes exporters, `init_logging` now applies `cfg.sampling`, and `build_dispatch` builds a subscriber for scoped use.
- **bench**: semantic similarity rejects empty or dimension-inconsistent provider embeddings instead of scoring them as zero similarity.
- **worker**: pool shutdown reports accepted but unstarted work as cancelled, keeping it distinct from rejected submissions and failures in running tasks.
- **process**: a descendant that outlives the leader and keeps the output pipes open no longer fails observed runs with a delivery timeout when the lifecycle policy owns the process group. After the post-exit grace period the async, PTY and persistent runners end the group, then deliver every byte. Policies that do not own descendants, and stalled sinks, still report the timeout.
- **auth**: Argon2 password verification returns an error for malformed or unsupported hashes instead of reporting them as a password mismatch.
- **git**: `GitCli` and version build metadata ignore inherited repository variables such as `GIT_DIR`, so inside a git hook they act on their own directory instead of the hook's repository. `REPOSITORY_ENV_VARS` lists them for callers that run git themselves.
- **media**: SRT and VTT timestamps beyond the millisecond range return an error instead of overflowing.
- **database**: `QueryParams::offset` saturates instead of overflowing on very large page numbers from query strings.
- **process**: PTY runs release the parent's terminal handles after spawn, so Linux output readers finish when the child exits instead of waiting out the grace period.

### Security

- **Breaking (cache-redis, discovery)**: Redis and Consul connect over verified TLS by default. Use `insecure = true` (Redis) or `scheme = "http"` (discovery) for plaintext. `ConsulDiscovery::new` now takes `&DiscoveryConfig`, which gains `tls`, and Redis passwords are no longer interpolated into a connection URL. Redis connection setup now honors `connect_timeout` instead of the client library's 1s/500ms defaults.
- **Breaking (tool)**: sensitive-invocation regexes use real regular expressions with search semantics (anchor with `^…$` for a full match), values of the wrong type or arrays count as sensitive, and `Registry::register` rejects malformed predicates.
- **Breaking (skill)**: `WarnOnlyVerifier` no longer reports signed manifests as `Verified`; it warns because no signature is checked.
- **Breaking (authz)**: deny policies now apply when a referenced attribute is missing, and `Engine::new` rejects malformed conditions and policies without actions or resources.
- **Breaking (auth)**: rotation never extends an expiring API key, and validation enforces both expiry and grace. `Key::is_expired_past_grace` is now `Key::is_expired`.
- **Breaking (httpclient, storage-supabase)**: cross-origin redirects are refused, because custom credential headers such as `x-api-key` or `apikey` followed them. The Supabase store follows no redirects. `HttpClient::from_parts` and `SupabaseStore::new_with_client` are removed because an injected client could not enforce this.
- **Breaking (fs)**: archive extraction no longer restores setuid, setgid, sticky, or group/world write bits from untrusted archives.
- **Breaking (media-ffmpeg)**: every string placed in a filtergraph is escaped for both parsing levels, closing filter injection that bypassed `path_root`. Invalid colors and parameter types are errors, LUT and HLS segment paths are confined, RTMP outputs require an `rtmp(s)://` URL, and unknown filter names or arbitrary `OutputConfig::extra` options require `Config::with_raw_passthrough`.
- **Breaking (git)**: `GitCli` rejects revisions, refs, remotes, refspecs, and config keys that are empty or start with `-`, which git would parse as options (`GitError::InvalidOperand`). The `extra_args` passthrough on every options type is removed.
- Releases publish to crates.io through trusted publishing from the protected `release` environment; no long-lived registry token is used.
- **Breaking (time)**: Replace unmaintained `chrono` with `jiff::Timestamp` for UTC timestamps, keeping the RFC 3339 wire format. Reset token generation now reports out-of-range expiry, and API-key rotation uses `jiff::SignedDuration`.
- Update `libz-sys`, `libsqlite3-sys`, `serde_json` and `url` to patched releases. NATS keeps token and username/password authentication without enabling the unused NKey dependency.
- Update `rustls` to 0.23.46, `quinn-proto` to 0.11.19 and `zip` to 9 to resolve RUSTSEC-2026-0346 to 0349 and the `quinn-proto` and `zip` advisories; `rskit-fs` archive extraction adapts to the zip 9 name API.
- Update `rustls-webpki` to 0.103.16, and `webpki-roots` and `webpki-root-certs` to 1.0.10, to resolve RUSTSEC-2026-0381, 0382 and 0383 (distrusted emSign intermediates).
- Refresh all lockfiles: `libz-sys` 1.1.32 resolves RUSTSEC-2026-0418, and the unmaintained `pin-utils` (RUSTSEC-2026-0441) leaves the graph.
- Update `tokio` to 1.54.1 and `ctutils` to 0.4.5 to resolve RUSTSEC-2026-0386 and RUSTSEC-2026-0385; the `rskit-process` PTY master registers its fd with `AsyncFd::register`.
- **Breaking (git)**: update `git2` to 0.22 (libgit2 2.0) to resolve RUSTSEC-2026-0706. `GitError::Internal` carries the new `git2::Error` type, system libgit2 builds need 2.0, SHA-256 repositories are rejected, and non-UTF-8 branch names return errors instead of empty names.
- Update `serde` to 1.0.230 to leave the yanked 1.0.229.

## [v0.2.0-alpha.8] - 2026-08-16

### Added

- **util**: RFC 2822/5322 date-time parsing and formatting.
- **cli**: semantic action styling and configurable signal-driven shutdown.
- **process**: supervised child lifetimes across cancellation, shutdown, and scope exit.
- **git**: bounded revision-file reads and signed annotated tags with actionable signing errors.

### Changed

- Make Toven the canonical release and repository-gate driver while retaining rskit-specific policy checks.
- **Breaking (process)**: rename `SignalPolicy` to `LifecyclePolicy`.

### Fixed

- Propagate storage service failures instead of reporting false absence; bound Redis operations.
- Honor each supervised child's own shutdown policy.

## [v0.2.0-alpha.7] - 2026-08-02

### Added

- **git**: opt-in vendored OpenSSL and deterministic `main` initialization with explicit overrides.
- **codec**: YAML support for configuration-shaped documents.
- **testutil**: reusable golden comparisons, normalization, and explicit blessing.
- Configure split-workspace Toven release/coverage previews.
- **util**: typed SHA-256 digests and bounded streaming hashing.
- **fs**: deterministic archives and bounded extraction rejecting traversal and links.

### Fixed

- Classify process spawn failures and Git push/authentication/identity errors accurately.
- Stabilize image-resize performance comparisons under concurrent test load.

## [v0.2.0-alpha.6] - 2026-07-19

### Changed

- Organize CLI, benchmark, agent, media, data, transport, and auth code by concern with cohesive parameter models.
- Add advisory crowded-module detection.
- Expand real TLS, shutdown, and failure-path server coverage.
- Keep documentation prose naturally wrapped; remove mechanical prose-format gates.
- Reduce optional schema-validation, logging, and image-transform dependency footprints.
- Retry transient release-registry lookups with bounded backoff.
- Reject invalid media chunking configuration.
- **Breaking (vectorstore)**: `upsert` accepts `Point`; `search` accepts `SearchQuery`.
- **Breaking (storage)**: `upload` accepts `UploadOptions`; remove `upload_with_progress`.
- **Breaking (auth)**: `Manager::issue_key` accepts `KeySpec`.
- **Breaking (server)**: remove no-op request-ID, tracing, body-limit, and timeout builders; those layers remain automatic.

## [v0.2.0-alpha.5] - 2026-07-18

### Added

- **workload**: config-selected external container/pod orchestration and lifecycle contracts.
- Opt-in SQLite database and Supabase storage adapters.
- **cli**: interactive/line/scripted prompts, semantic glyphs/colors, and status feedback.
- **util**: unique-name resolution, bounded glob matching, and nearest-name suggestions.
- **fs**: owned debounced change streams.
- **process**: Unix PTY output.
- **stream**: bounded debounce batching.
- **errors**: cause-preserving advisory hints.

### Changed

- **Breaking (dataset)**: unify collection under `Collector<T>` with injected sinks and validators.
- **Breaking (worker)**: rename workload vocabulary to task/scheduler vocabulary, including `SchedulerConfig`, `TaskSpec`, `TaskBatch`, and `Scheduler`.
- **Breaking (messaging)**: receives require a positive timeout and return typed timeout errors.
- **Breaking (cli)**: live output uses a bounded virtual terminal; `LiveConfig` takes `rows` and `cols` instead of `tail_lines` and `width`.
- Apply shared workspace lints to examples and organize CLI/stream/process code by concern.
- Report watcher rescan requirements and bound process output draining after child exit.

### Fixed

- Restore non-Unix process compilation.
- Clean up blocking-runner children and workers on early failures.
- Update cargo-deny invocation compatibility.

## [v0.2.0-alpha.1] - 2026-06-29

### Added

- Coordinated workspace minor/major bumps, including new crates.
- **stream**: canonical async operators, fan-out, sinks, and owned cancellable tasks.
- **util**: shared content/SHA-256 hashing and dynamic templates.
- **process**: persistent output observers.
- **testutil**: serialized, restoring working-directory guards.
- **config**: composite merge identities, unique-key checks, and document-driven includes.

### Changed

- **Breaking (process)**: `PersistentConfig` adds `output_observer`; struct literals must supply it.
- **Breaking (git)**: tag messages use `Option<&str>`; `None` means lightweight and `Some` means annotated.
- **Breaking (config)**: custom `MergeIdentity` implementations provide `label` and `identity_of` instead of `identity_key`.
- Restore downward config layering and reuse canonical hashing/templates.
- Extend inherited documentation and workspace lints.

### Removed

- **Breaking**: remove `rskit-pipeline`; stream APIs move to `rskit-stream`, and sequential execution belongs to `rskit-chain`.
- Remove `observability::init_tracer` in favor of `tracer_provider`, and legacy bench `report`/`metrics` modules in favor of `report_gen`/`metric`.
- Remove unused direct adapter HTTP dependencies.

### Fixed

- Restore benchmark coverage acceptance.

## [v0.1.0-alpha.3] - 2026-06-21

### Added

- Document consumer-neutral foundation contracts and add a core-only CLI example.

### Changed

- Give logging ownership of its configuration with an optional setup stack, restoring downward config layering.
- Remove unused dependencies across foundation, composition, transport, data, AI, and infrastructure crates.

### Fixed

- Restore codec coverage acceptance.

## [v0.1.0-alpha.2] - 2026-06-16

### Changed

- Adopt independent crate versions, dependency-floor cascades, and facade release-train bumps.
- Keep rate-limited publishing responsive to deadlines.

### Fixed

- Include inherited dependency-floor changes and correct backport baselines in releases.
- Remove hard-coded cryptographic values from generation and test paths.
- Publish in dependency order including development dependencies.

### Documentation

- Align versioning and release guides with independent crate versions and future workspace boundaries.

## [v0.1.0-alpha.1] - 2026-06-14

Initial alpha baseline for reusable Rust infrastructure.

### Baseline capabilities

- Foundation: errors, config, logging, lifecycle, DI, validation, filesystem, resilience, workers, streams, schemas, process execution, and composition.
- Services: HTTP/gRPC/SSE, discovery, authentication, authorization, and security policy.
- Data: databases, caches, storage, messaging, vectors, datasets, Git, CLI, benchmarks, and testing.
- AI: LLMs, embeddings, inference, agents, tools, skills, MCP, and provider adapters.
- Media: shared vocabulary, image/audio handling, and FFmpeg processing.
- Contrib: Redis, cloud storage, messaging, vector, model, inference, and media integrations.

### Release model

- Lock-step alpha versions across publishable crates; `rskit-suite` is imported as `rskit`.
- Separate core, contrib, and example workspaces; examples are validated but not published.
- Dependency-ordered publishing with the facade last.

### Quality and supply chain

- Build, test, lint, docs, coverage, dependency, topology, public-API, and publication gates.
- SHA-pinned actions, signed SBOM artifacts, and contribution/security/release policies.

### Stability notice

Alpha APIs may change before the stable release.

[Unreleased]: https://github.com/kbukum/rskit/compare/v0.2.0-alpha.8...HEAD
[v0.2.0-alpha.8]: https://github.com/kbukum/rskit/compare/v0.2.0-alpha.7...v0.2.0-alpha.8
[v0.2.0-alpha.7]: https://github.com/kbukum/rskit/compare/v0.2.0-alpha.6...v0.2.0-alpha.7
[v0.2.0-alpha.6]: https://github.com/kbukum/rskit/compare/v0.2.0-alpha.5...v0.2.0-alpha.6
[v0.2.0-alpha.5]: https://github.com/kbukum/rskit/compare/v0.2.0-alpha.4...v0.2.0-alpha.5
[v0.2.0-alpha.1]: https://github.com/kbukum/rskit/compare/v0.1.0-alpha.3...v0.2.0-alpha.1
[v0.1.0-alpha.3]: https://github.com/kbukum/rskit/compare/v0.1.0-alpha.2...v0.1.0-alpha.3
[v0.1.0-alpha.2]: https://github.com/kbukum/rskit/compare/v0.1.0-alpha.1...v0.1.0-alpha.2
[v0.1.0-alpha.1]: https://github.com/kbukum/rskit/releases/tag/v0.1.0-alpha.1
