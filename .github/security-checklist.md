# Security checklist

rskit is a library: callers own deployment, so these items cover what the crates and the release pipeline guarantee. Each names the check or test that proves it; rules live in [security and runtime](engineering.md#security-and-runtime). When a change touches an item, run its proof and keep it passing. An item without proof does not belong here.

## Untrusted input

| Item | Proof |
|---|---|
| Parsers of external input do not panic | Fuzz targets in [`fuzz/`](../fuzz/fuzz_targets/), run by [deep tests](workflows/deep-tests.yml); `toven run readiness` requires them |
| Subprocesses never go through a shell | `argv_only_execution_prevents_shell_injection` (`rskit-process` integration tests) |
| Git ignores a hook's repository variables | `explicit_directory_operations_leave_the_hook_repository_untouched` (`rskit-git`), `scripts/tests/test_hook_environment.py` |
| Caller values never reach git as options | `option_like_operands_are_rejected_without_side_effects` (`rskit-git`) |
| Caller strings cannot change an FFmpeg filtergraph or escape its path root | `filter_injection` tests and `ffmpeg_reads_escaped_values_back_unchanged` (`rskit-media-ffmpeg`) |
| SQL identifiers are validated and values bound | `rejects_unsafe_column_identifiers`, `tenant_value_is_bound_data_not_identifier` (`rskit-database`) |
| Root-confined paths cannot escape | `rejects_existing_paths_outside_root` (`rskit-fs` path tests) |
| Archive extraction rejects traversal and symlinks | `extract_tar_gz_rejects_a_traversal_member` and the symlink cases (`rskit-fs` archive tests) |
| Archive extraction drops setuid, setgid, and shared write bits | `extraction_drops_special_and_shared_write_bits` (`rskit-fs`) |
| Credential headers never follow a redirect to another origin | `cross_origin_redirects_are_refused_before_custom_credentials_leave` (`rskit-httpclient`), `redirects_are_never_followed` (`rskit-storage-supabase`) |

## Authentication, authorization, and secrets

| Item | Proof |
|---|---|
| JWTs with `none`, a wrong secret, or expired claims are rejected | `jwt_algorithm_rejects_none_and_legacy_internal_spellings`, `jwt_wrong_secret_rejected`, `jwt_expired_token_rejected` (`rskit-auth`) |
| Symmetric JWT signing needs explicit opt-in | `codec_rejects_symmetric_hmac_without_explicit_opt_in` (`rskit-auth`) |
| Malformed password hashes are errors, not mismatches | `verify_reports_unsupported_hash_as_error_not_mismatch` (`rskit-auth`) |
| Authorization denies by default and deny overrides grants | `default_deny_applies_when_nothing_matches`, `explicit_deny_overrides_role_grants` (`rskit-authz`) |
| Deny rules fail closed on missing attributes and malformed rules are rejected | `deny_policies_fail_closed_when_an_attribute_is_missing`, `malformed_policies_and_permissions_are_rejected` (`rskit-authz`) |
| Sensitive tool predicates fail closed | `deny_on_sensitive_uses_real_regex_and_fails_closed_on_type_mismatch`, `register_rejects_malformed_sensitive_predicates` (`rskit-tool`) |
| API key rotation never extends a key's lifetime | `expiry_ends_a_key_even_inside_its_grace_period` (`rskit-auth`) |
| Redis and Consul use TLS unless plaintext is explicit | `default_connections_start_a_tls_handshake` (`rskit-cache-redis`), `consul_connects_with_tls_by_default` (`rskit-discovery`) |
| Ciphertext does not open with another key | `test_decrypt_with_wrong_key_fails` (`rskit-encryption`) |
| Sensitive fields are masked in logs and HTTP debug output | `rskit-logging` masking tests; `body_accessors_and_debug_do_not_expose_body_contents` (`rskit-httpclient`) |

## Code, dependencies, and releases

| Item | Proof |
|---|---|
| No runtime `unwrap`, `expect`, or `panic!`; `unsafe` blocks carry `SAFETY:` comments | `toven run readiness` (CI Security job) |
| No committed secrets | gitleaks on commit and over history (`make lint-repo`, CI Repository Checks) |
| No advisories, disallowed licenses, or unknown sources | `make deny` and `toven run readiness` (CI Security job) |
| Builds use the committed lockfiles | `make check-locked` (CI Lockfiles job) |
| Workflows are SHA-pinned, least-privilege, and do not persist credentials | actionlint and zizmor (`make lint-repo`); `toven run readiness` |
| Publishing uses short-lived OIDC tokens from a protected environment; SBOMs are signed | [release workflow](workflows/release.yml), [trusted publishing](../docs/RELEASING.md#trusted-publishing) |
