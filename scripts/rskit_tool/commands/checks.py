"""Guardrail check commands."""

from __future__ import annotations

import argparse
import os
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace

from ..cargo import discover_packages, package_manifest
from ..paths import ROOT, WORKSPACES
from ..process import run

DISALLOWED_L7_EDGES = (
    ("rskit-inference", "rskit-llm"),
    ("rskit-inference", "rskit-embedding"),
    ("rskit-embedding", "rskit-llm"),
    ("rskit-embedding", "rskit-inference"),
    ("rskit-tool", "rskit-llm"),
    ("rskit-tool", "rskit-mcp"),
    ("rskit-tool", "rskit-agent"),
    ("rskit-mcp", "rskit-llm"),
    ("rskit-observability", "rskit-ai"),
    ("rskit-observability", "rskit-llm"),
)


@dataclass(frozen=True)
class DependencyVersion:
    """External workspace dependency version declaration."""

    name: str
    package: str
    version: str


def add_parser(subparsers: argparse._SubParsersAction[argparse.ArgumentParser]) -> None:
    """Register check commands."""

    parser = subparsers.add_parser("check", help="Repository guardrail checks")
    check_sub = parser.add_subparsers(dest="check_command", required=True)

    check_sub.add_parser("l7-edges", help="Check disallowed L7 dependency edges").set_defaults(func=run_l7_edges)
    check_sub.add_parser("workspace-deps-sync", help="Check workspace dependency version sync").set_defaults(
        func=run_workspace_deps_sync
    )
    check_sub.add_parser("topology", help="Check module topology guardrails").set_defaults(func=run_topology)
    check_sub.add_parser(
        "crowded-modules",
        help="Advisory: flag module directories with many separable files (CROWDED_MODULE_FILES)",
    ).set_defaults(func=run_crowded_modules)

    public_api = check_sub.add_parser("public-api", help="Check public API diff/generation")
    public_api.add_argument("package", nargs="?", default="rskit-suite")
    public_api.set_defaults(func=run_public_api)

    check_sub.add_parser(
        "readiness",
        help="Run the repository guardrail sweep (SHA-pin, panic/unsafe hazards, deny/audit, fuzz targets)",
    ).set_defaults(func=run_readiness)


# Fuzz targets that must exist for the parser/validator/auth/codec/schema surfaces
# the security baseline requires continuous fuzzing for.
REQUIRED_FUZZ_TARGETS = (
    "auth_jwt_decode",
    "codec_framing",
    "database_query",
    "encryption_envelope",
    "errors_problem_detail",
    "http_request_parse",
    "jwt_parser",
    "schema_validation",
    "subtitle_parsers",
    "util_parsers",
    "validation_inputs",
)


def run_readiness(args: argparse.Namespace) -> int:
    """Run the repository guardrail sweep.

    A per-change supply-chain and API gate distinct from Toven's release-readiness
    preflight: it enforces the topology/L7/public-API guardrails, SHA-pinned
    Actions, the no-runtime-panic and forbid-unsafe policies, dependency-version
    sync, cargo-deny/cargo-audit, and the required fuzz-target set. Toven owns the
    release preflight (clean tree, changelog, registry idempotency); this owns the
    rskit-specific hazards Toven cannot know about.
    """

    print("==> Checking repository guardrails...")
    for check_args, check in (
        (args, run_topology),
        (args, run_l7_edges),
        (SimpleNamespace(package="rskit-suite"), run_public_api),
    ):
        status = check(check_args)
        if status != 0:
            return status

    print("==> Checking GitHub Actions are SHA-pinned...")
    completed = run(
        [
            "git",
            "grep",
            "-n",
            "-E",
            r"uses: [^[:space:]#@]+([[:space:]]*$|@((v[0-9][^[:space:]#]*)|main|master|stable)([[:space:]#]|$))",
            "--",
            ".github/workflows",
        ],
        capture=True,
        check=False,
    )
    if completed.returncode == 0:
        print(completed.stdout, end="")
        print("error: unpinned GitHub Actions references found", file=sys.stderr)
        return 1
    if completed.returncode not in (0, 1):
        print(completed.stderr, file=sys.stderr, end="")
        return completed.returncode

    for label, check in (
        ("Sweeping library runtime panic and dynamic public API hazards", check_runtime_panic_hazards),
        ("Checking unsafe policy", check_unsafe_policy),
    ):
        print(f"==> {label}...")
        findings = check()
        if findings:
            print("\n".join(findings), file=sys.stderr)
            print(f"error: release-blocking {label.lower()} found", file=sys.stderr)
            return 1

    print("==> Running cargo-deny...")
    if run_workspace_deps_sync(args) != 0:
        return 1
    run(
        [
            "cargo",
            "deny",
            "--manifest-path",
            "core/Cargo.toml",
            "--config",
            "deny.toml",
            "check",
            "licenses",
            "advisories",
            "sources",
            "bans",
        ]
    )
    run(
        [
            "cargo",
            "deny",
            "--manifest-path",
            "contrib/Cargo.toml",
            "--config",
            "deny.contrib.toml",
            "check",
            "licenses",
            "advisories",
            "sources",
            "bans",
        ]
    )
    run(
        [
            "cargo",
            "deny",
            "--manifest-path",
            "examples/Cargo.toml",
            "--config",
            "deny.examples.toml",
            "check",
            "licenses",
            "advisories",
            "sources",
            "bans",
        ]
    )

    print("==> Running cargo-audit...")
    for manifest in WORKSPACES.values():
        audit_lockfile(manifest)

    print("==> Checking fuzz targets exist...")
    missing = [
        target for target in REQUIRED_FUZZ_TARGETS if not (ROOT / "fuzz" / "fuzz_targets" / f"{target}.rs").exists()
    ]
    if missing:
        for target in missing:
            print(f"error: missing fuzz target fuzz/fuzz_targets/{target}.rs", file=sys.stderr)
        return 1
    print("✓ Repository guardrail sweep passed")
    return 0


def audit_lockfile(manifest: Path) -> None:
    """Audit the lockfile, verifying Cargo's inactive chrono entry before exempting it."""

    lockfile = manifest.with_name("Cargo.lock")
    command = ["cargo", "audit", "--deny", "warnings", "--file", str(lockfile)]
    if any(package["name"] == "chrono" for package in load_toml(lockfile)["package"]):
        # Cargo records serde_with's disabled weak dependency in the lockfile (Cargo #10801).
        tree = run(
            [
                "cargo",
                "tree",
                "--manifest-path",
                str(manifest),
                "--locked",
                "--workspace",
                "--all-features",
                "--target",
                "all",
                "--edges",
                "normal,build,dev",
                "--prefix",
                "none",
                "--format",
                "{p}",
            ],
            capture=True,
        )
        if not any(line.startswith("chrono v") for line in tree.stdout.splitlines()):
            print(f"{lockfile.relative_to(ROOT)}: chrono is locked but unreachable; exempting RUSTSEC-2026-0543")
            command.extend(["--ignore", "RUSTSEC-2026-0543"])
    run(command)


def check_runtime_panic_hazards() -> list[str]:
    """Find runtime unwrap/expect/panic hazards outside test scopes."""

    hazard_re = re.compile(r"\b(?:unwrap|expect)\s*\(|panic!\s*\(")
    findings: list[str] = []
    for source_root in (ROOT / "core", ROOT / "contrib"):
        for path in sorted(source_root.glob("**/src/**/*.rs")):
            relative = path.relative_to(ROOT)
            if "target" in relative.parts:
                continue
            if relative.parts[:2] == ("core", "rskit-testutil") or path.name in {"tests.rs", "fixture_tests.rs"}:
                continue
            text = path.read_text(encoding="utf-8")
            if re.search(r"^\s*#!\[cfg\((?:.*\b)?test\b.*\)\]", text, re.MULTILINE):
                continue
            brace_depth = 0
            pending_cfg_test = False
            pending_test_attr = False
            pending_helper_fn = False
            test_block_depth: int | None = None
            test_fn_depth: int | None = None
            helper_fn_depth: int | None = None
            for line_no, line in enumerate(text.splitlines(), start=1):
                stripped = line.strip()
                in_test_scope = (
                    (test_block_depth is not None and brace_depth >= test_block_depth)
                    or (test_fn_depth is not None and brace_depth >= test_fn_depth)
                    or (helper_fn_depth is not None and brace_depth >= helper_fn_depth)
                )
                if re.match(r"#\[cfg\((?:.*\b)?test\b.*\)\]", stripped):
                    pending_cfg_test = True
                elif pending_cfg_test and re.search(r"\bmod\b", stripped):
                    in_test_scope = True
                    pending_cfg_test = False
                    if "{" in stripped:
                        test_block_depth = brace_depth + stripped.count("{")
                elif stripped.startswith("#[test") or stripped.startswith("#[tokio::test"):
                    pending_test_attr = True
                elif pending_test_attr and re.search(r"\bfn\b", stripped):
                    in_test_scope = True
                    pending_test_attr = False
                    if "{" in stripped:
                        test_fn_depth = brace_depth + stripped.count("{")
                elif pending_helper_fn:
                    in_test_scope = True
                    if "{" in stripped:
                        helper_fn_depth = brace_depth + stripped.count("{")
                        pending_helper_fn = False
                elif re.search(r"\bpub\s+(async\s+)?fn\s+(assert_|wait_for_message\b)", stripped):
                    in_test_scope = True
                    if "{" in stripped:
                        helper_fn_depth = brace_depth + stripped.count("{")
                    else:
                        pending_helper_fn = True
                elif stripped and not stripped.startswith("#"):
                    pending_cfg_test = False

                if (
                    not in_test_scope
                    and not stripped.startswith("#")
                    and not stripped.startswith("//")
                    and hazard_re.search(line)
                ):
                    findings.append(f"{relative}:{line_no}:{line}")
                brace_depth += line.count("{") - line.count("}")
                if test_block_depth is not None and brace_depth < test_block_depth:
                    test_block_depth = None
                if test_fn_depth is not None and brace_depth < test_fn_depth:
                    test_fn_depth = None
                if helper_fn_depth is not None and brace_depth < helper_fn_depth:
                    helper_fn_depth = None
    return findings


def check_unsafe_policy() -> list[str]:
    """Find unsafe blocks/functions without nearby SAFETY comment."""

    unsafe_re = re.compile(r"(^|[^A-Za-z0-9_])unsafe\s*(\{|fn\b|impl\b|trait\b)")
    findings: list[str] = []
    for source_root in (ROOT / "core", ROOT / "contrib"):
        for path in sorted(source_root.glob("**/src/**/*.rs")):
            relative = path.relative_to(ROOT)
            if path.name in {"tests.rs", "fixture_tests.rs"}:
                continue
            lines = path.read_text(encoding="utf-8").splitlines()
            for index, line in enumerate(lines):
                stripped = line.strip()
                if stripped.startswith("//") or stripped.startswith("#") or not unsafe_re.search(line):
                    continue
                window = lines[max(0, index - 4) : index + 1]
                if not any("SAFETY:" in candidate for candidate in window):
                    findings.append(f"{relative}:{index + 1}:{line}")
    return findings


def run_l7_edges(_args: argparse.Namespace) -> int:
    """Check direct normal-dependency edges that would reintroduce L7 coupling."""

    packages = {package.name: package for package in discover_packages()}
    errors: list[str] = []
    for parent, child in DISALLOWED_L7_EDGES:
        package = packages.get(parent)
        if package is None:
            errors.append(f"unable to locate workspace for crate: {parent}")
            continue
        manifest = WORKSPACES[package.workspace]
        completed = run(
            [
                "cargo",
                "tree",
                "--manifest-path",
                str(manifest),
                "-e",
                "normal",
                "--all-features",
                "-p",
                parent,
                "--depth",
                "1",
                "--prefix",
                "none",
            ],
            capture=True,
            check=False,
        )
        if completed.returncode != 0:
            errors.append(f"unable to inspect dependencies for crate: {parent}")
            continue
        deps = {line.split()[0] for line in completed.stdout.splitlines()[1:] if line.strip()}
        if child in deps:
            errors.append(f"disallowed dependency edge: {parent} -> {child}")
    if errors:
        for error in errors:
            print(error, file=os.sys.stderr)
        return 1
    return 0


def run_workspace_deps_sync(_args: argparse.Namespace) -> int:
    """Check workspace dependency version drift."""

    workspace_manifests = {name: load_toml(path) for name, path in WORKSPACES.items()}
    workspace_dependency_versions = {name: workspace_versions(path) for name, path in WORKSPACES.items()}
    errors: list[str] = []
    workspace_package_versions = {
        name: manifest.get("workspace", {}).get("package", {}).get("version")
        for name, manifest in workspace_manifests.items()
    }
    for name, version in sorted(workspace_package_versions.items()):
        if version != workspace_package_versions["core"]:
            errors.append(f"workspace.package.version: core={workspace_package_versions['core']!r}, {name}={version!r}")

    all_packages = sorted({package for versions in workspace_dependency_versions.values() for package in versions})
    for package in all_packages:
        owners = {
            name: versions[package] for name, versions in workspace_dependency_versions.items() if package in versions
        }
        package_versions = {dep.version for dep in owners.values()}
        if len(package_versions) > 1:
            details = ", ".join(f"{name} {dep.name}={dep.version!r}" for name, dep in sorted(owners.items()))
            errors.append(f"{package}: {details}")

    if errors:
        print("workspace dependency version drift detected:", file=os.sys.stderr)
        for error in errors:
            print(f"  - {error}", file=os.sys.stderr)
        print(
            "Keep shared external dependency versions aligned in core/Cargo.toml, "
            "contrib/Cargo.toml, and examples/Cargo.toml, or remove the unused declaration.",
            file=os.sys.stderr,
        )
        return 1
    print("workspace dependency versions are synced")
    return 0


def run_topology(_args: argparse.Namespace) -> int:
    """Run topology guardrails."""

    errors: list[str] = []
    core_workspace = load_toml(ROOT / "core" / "Cargo.toml")
    core_workspace_deps = core_workspace.get("workspace", {}).get("dependencies", {})
    if not isinstance(core_workspace_deps, dict):
        core_workspace_deps = {}

    for cargo_toml in sorted((ROOT / "core").glob("*/Cargo.toml")):
        manifest = load_toml(cargo_toml)
        package = manifest.get("package", {})
        crate = package.get("name", cargo_toml.parent.name)
        rel = cargo_toml.relative_to(ROOT).as_posix()

        for table_name, deps in dependency_tables(manifest):
            for dep_name, dep in deps.items():
                dep_path = path_value(dep)
                if dep_path is None:
                    continue
                resolved = (cargo_toml.parent / dep_path).resolve()
                try:
                    target = resolved.relative_to(ROOT).as_posix()
                except ValueError:
                    continue
                if target.startswith("contrib/") and crate != "rskit":
                    errors.append(
                        f"{rel}: {table_name}.{dep_name} points to {target}; "
                        "only the facade may aggregate contrib adapters"
                    )
                if target.startswith("core/rskit-server") and crate == "rskit-grpc":
                    errors.append(f"{rel}: rskit-grpc must not depend on rskit-server")

        if crate == "rskit-util":
            for table_name, deps in dependency_tables(manifest):
                for dep_name, dep in deps.items():
                    effective_name = package_name(dep_name, dep)
                    internal_target = internal_dependency_target(cargo_toml.parent, core_workspace_deps, dep_name, dep)
                    if effective_name.startswith("rskit-") and internal_target is not None:
                        errors.append(
                            f"{rel}: L0 utility crate must not depend on internal "
                            f"{table_name}.{dep_name} ({effective_name}) pointing to {internal_target}"
                        )

        if crate in {"rskit-http", "rskit-discovery"}:
            for table_name, bootstrap in dependency_entries(manifest, "rskit-bootstrap"):
                if not is_optional(bootstrap):
                    errors.append(f"{rel}: {table_name}.rskit-bootstrap must be optional for {crate}")

        if crate == "rskit-server":
            heavy = (
                "axum",
                "base64",
                "hyper",
                "hyper-util",
                "rskit-http",
                "rskit-security",
                "rustls",
                "rustls-pemfile",
                "tokio-rustls",
                "tonic",
                "tonic-health",
                "tonic-reflection",
                "tower",
                "tower-http",
                "tower-layer",
                "tower-service",
            )
            for dep_name in heavy:
                for table_name, dep in dependency_entries(manifest, dep_name):
                    if not is_optional(dep):
                        errors.append(f"{rel}: heavy transport dependency {table_name}.{dep_name} must be optional")

    for removed in ("core/rskit-integration/Cargo.toml",):
        if (ROOT / removed).exists():
            errors.append(f"{removed}: removed boundary crate still exists")

    if errors:
        print("Topology check failed:", file=os.sys.stderr)
        for error in errors:
            print(f"  - {error}", file=os.sys.stderr)
        return 1
    print("Topology check passed")
    return 0


def find_crowded_modules(roots: list[Path], threshold: int) -> list[tuple[str, int]]:
    """Return ``(relative_path, count)`` for module dirs whose non-aggregator file count exceeds
    ``threshold``.

    Counts ``.rs`` files directly in each directory, excluding the ``mod.rs``/``lib.rs``
    aggregators and ``test_support.rs``; ``tests/`` and ``test_support`` subtrees are not walked.
    """

    findings: list[tuple[str, int]] = []
    for root in roots:
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = sorted(d for d in dirnames if d not in ("tests", "test_support"))
            count = sum(
                1 for name in filenames if name.endswith(".rs") and name not in ("mod.rs", "lib.rs", "test_support.rs")
            )
            if count > threshold:
                try:
                    rel = Path(dirpath).relative_to(ROOT).as_posix()
                except ValueError:
                    rel = Path(dirpath).as_posix()
                findings.append((rel, count))
    return sorted(findings)


def run_crowded_modules(_args: argparse.Namespace) -> int:
    """Advisory: surface module directories that have accumulated many separable files.

    A directory under ``core/**/src`` or ``contrib/**/src`` that holds many non-aggregator
    ``.rs`` files (excluding ``mod.rs``/``lib.rs``, ``tests/`` trees, and ``test_support``) is a
    candidate for lifting cohesive groups into concern-named submodule folders (nested
    ``mod.rs``). File count alone is not a verdict — a flat set of files that all serve one tightly
    coupled concern is legitimate; this only surfaces the candidate to judge. The
    ``CROWDED_MODULE_FILES`` default (15) is a deliberately conservative backstop above the
    "roughly >5-10" judgment range in the docs, to avoid flagging legitimate modules;
    author/reviewer judgment stays the primary signal. Advisory only — never gating.
    """

    threshold = int(os.environ.get("CROWDED_MODULE_FILES", "15"))
    roots = [*sorted((ROOT / "core").glob("*/src")), *sorted((ROOT / "contrib").glob("*/*/src"))]
    for rel, count in find_crowded_modules(roots, threshold):
        print(
            f"warning: crowded module ({count} non-aggregator files) — consider grouping "
            f"separable concerns into a concern-named submodule folder: {rel}",
            file=os.sys.stderr,
        )
    return 0


def run_public_api(args: argparse.Namespace) -> int:
    """Check public API diff or generation."""

    crate = args.package
    manifest = package_manifest(crate)
    toolchain = os.environ.get("RUSTDOC_JSON_TOOLCHAIN", "nightly")
    command = ["cargo", f"+{toolchain}", "public-api"]
    diff_command = [*command, "diff", "--manifest-path", str(manifest), "-p", crate]
    list_command = [*command, "--manifest-path", str(manifest), "-p", crate]
    print(f"Checking public API for {crate} using {manifest.relative_to(ROOT)}...")
    completed = run(diff_command, capture=True, check=False)
    if completed.returncode != 0:
        output = f"{completed.stdout}{completed.stderr}"
        if f"Could not find crate `{crate}`" in output:
            print(f"No published baseline found for {crate}; validating current public API generation instead.")
            run(list_command)
            return 0
        print(output, file=os.sys.stderr, end="")
        return 1
    print(completed.stdout, end="")
    return 0


def load_toml(path: Path) -> dict:
    """Load TOML."""

    with path.open("rb") as handle:
        return tomllib.load(handle)


def dependency_version(dep_name: str, dep: object) -> DependencyVersion | None:
    """Extract a dependency version declaration."""

    if isinstance(dep, str):
        return DependencyVersion(dep_name, dep_name, dep)
    if not isinstance(dep, dict):
        return None
    if "path" in dep or dep.get("workspace") is True:
        return None
    version = dep.get("version")
    if not isinstance(version, str):
        return None
    package = dep.get("package")
    return DependencyVersion(dep_name, package if isinstance(package, str) else dep_name, version)


def workspace_versions(manifest_path: Path) -> dict[str, DependencyVersion]:
    """Return external workspace dependency versions."""

    dependencies = load_toml(manifest_path).get("workspace", {}).get("dependencies", {})
    if not isinstance(dependencies, dict):
        return {}
    versions: dict[str, DependencyVersion] = {}
    for dep_name, dep in dependencies.items():
        version = dependency_version(dep_name, dep)
        if version is not None and not version.package.startswith("rskit"):
            versions[version.package] = version
    return versions


def dependency_tables(manifest: dict) -> list[tuple[str, dict]]:
    """Return dependency tables from a manifest."""

    tables: list[tuple[str, dict]] = []
    for name in ("dependencies", "dev-dependencies", "build-dependencies"):
        table = manifest.get(name, {})
        if isinstance(table, dict):
            tables.append((name, table))
    target = manifest.get("target", {})
    if isinstance(target, dict):
        for cfg_name, cfg in target.items():
            if isinstance(cfg, dict):
                for dep_name in ("dependencies", "dev-dependencies", "build-dependencies"):
                    table = cfg.get(dep_name, {})
                    if isinstance(table, dict):
                        tables.append((f"target.{cfg_name}.{dep_name}", table))
    return tables


def is_optional(dep: object) -> bool:
    """Return true when a dependency declaration is optional."""

    return isinstance(dep, dict) and dep.get("optional") is True


def path_value(dep: object) -> str | None:
    """Return dependency path value."""

    if isinstance(dep, dict):
        value = dep.get("path")
        if isinstance(value, str):
            return value
    return None


def package_name(dep_name: str, dep: object) -> str:
    """Return effective package name for a dependency."""

    if isinstance(dep, dict):
        value = dep.get("package")
        if isinstance(value, str):
            return value
    return dep_name


def is_workspace_dependency(dep: object) -> bool:
    """Return true when dependency uses workspace inheritance."""

    return isinstance(dep, dict) and dep.get("workspace") is True


def internal_dependency_target(manifest_dir: Path, workspace_deps: dict, dep_name: str, dep: object) -> str | None:
    """Resolve an internal dependency target path."""

    dep_path = path_value(dep)
    if dep_path is None and is_workspace_dependency(dep):
        workspace_dep = workspace_deps.get(dep_name) or workspace_deps.get(package_name(dep_name, dep))
        dep_path = path_value(workspace_dep)
        manifest_dir = ROOT / "core"
    if dep_path is None:
        return None
    resolved = (manifest_dir / dep_path).resolve()
    try:
        target = resolved.relative_to(ROOT).as_posix()
    except ValueError:
        return None
    if target.startswith("core/") or target.startswith("contrib/"):
        return target
    return None


def dependency_entries(manifest: dict, name: str) -> list[tuple[str, object]]:
    """Return dependency entries with a given name."""

    return [(table_name, deps[name]) for table_name, deps in dependency_tables(manifest) if name in deps]


def features(manifest: dict) -> dict:
    """Return features table."""

    table = manifest.get("features", {})
    return table if isinstance(table, dict) else {}
