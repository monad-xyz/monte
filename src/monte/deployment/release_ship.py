"""Build release binaries on one host and install them on others.

A host that runs recorders and strategies can rebuild in place with
`build-release.sh --pull`, but a release build takes every core and several
GB of memory for minutes, which the processes it runs feel as latency. This
plan builds on another host instead — a production-tier builder that shares
production's operator trust boundary (not a lower-trust research host), or a
build whose `SHA256SUMS` is compared against an independent rebuild — and
installs the binaries on each target host without building there:

1. The build host pulls, builds, and stages the binaries, their commit, and
   `SHA256SUMS` over `bin/*`.
2. The bundle comes back to the machine running this plan, which records its
   SHA-256 and verifies it before each upload to a target host. The hosts
   never need SSH access to each other.
3. Each target host verifies `SHA256SUMS` (and that every binary in `bin/` is
   listed in it), checks that every binary links against its libraries,
   fast-forwards its checkout to the bundle's commit, and renames each binary
   into `target/release`. A running service keeps its old binary until it is
   restarted, exactly as after a build in place. Nothing is restarted.

`SHA256SUMS` catches corruption and transit tampering, not a compromised build
host: keep the builder in the production trust boundary or compare against an
independent rebuild.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import shlex
import subprocess
from typing import Sequence

from monte._hashing import file_sha256
from monte._subprocess import (
    join_remote_commands_in_dir,
    run_checked,
    scp_from_argv,
    scp_to_argv,
)
from monte.deployment import control_repo
from monte.deployment.hosts import (
    HostDeployAction,
    HostDeployConfig,
    HostDeployPlan,
    Runner,
    _as_service_user,
    _build_release_command,
    _ssh_action,
    host_config_placeholders,
)
from monte.deployment.services import DeploymentConfig
from monte.deployment.staging import Staging, create_remote_dir_command, with_cleanup

DEFAULT_LOCAL_BUNDLE = "/tmp/monte-release.tar.gz"
# Under the checkout's target/, so the service user owns them and a staged
# binary renames into target/release on the same filesystem.
STAGE_DIR = "target/ship-release"
BUNDLE_FILE = "target/ship-release.tar.gz"
INCOMING_DIR = "target/ship-incoming"
# Inside the owner-only staging directory each target host gets.
REMOTE_UPLOAD_NAME = "release.tar.gz"


@dataclass(frozen=True)
class ReleaseShipResult:
    results: tuple[subprocess.CompletedProcess[str], ...]
    bundle_sha256: str


def build_release_ship_plan(
    *,
    build_host: HostDeployConfig,
    target_hosts: Sequence[HostDeployConfig],
    services_config: DeploymentConfig,
    local_bundle: str = DEFAULT_LOCAL_BUNDLE,
    staging_token: str | None = None,
    extension_manifest: str | None = None,
) -> HostDeployPlan:
    if not target_hosts:
        raise ValueError("at least one target host is required")
    build_repo = _repo_path(build_host, services_config)
    resolved_manifest = extension_manifest or build_host.extension_manifest
    build_args: list[str] = ["--pull"]
    if resolved_manifest:
        build_args.extend(["--extension-manifest", resolved_manifest])
    build_args.extend(["--stage", f"{build_repo}/{STAGE_DIR}"])
    actions = [
        _ssh_action(
            build_host,
            f"build and stage release binaries on {build_host.label}",
            _build_release_command(
                services_config,
                build_repo,
                build_host.rust_toolchain,
                tuple(build_args),
            )
            + " && "
            + _as_service_user(
                services_config,
                join_remote_commands_in_dir(
                    build_repo,
                    [f"tar -czf {BUNDLE_FILE} -C {STAGE_DIR} COMMIT SHA256SUMS bin"],
                ),
            ),
        ),
        HostDeployAction(
            kind="download",
            description=f"download release bundle from {build_host.label}",
            argv=tuple(
                scp_from_argv(
                    build_host.ssh_target,
                    f"{build_repo}/{BUNDLE_FILE}",
                    local_bundle,
                    ssh_args=build_host.ssh_args,
                    ssh_port=build_host.ssh_port,
                    compress=False,
                )
            ),
        ),
    ]
    stage = Staging.create(staging_token)
    upload = stage.remote(REMOTE_UPLOAD_NAME)
    cleanup = []
    for host in target_hosts:
        # The SSH user made it and the install step removes it; this covers
        # a run that stops between the two.
        cleanup.append(
            _ssh_action(
                host,
                f"remove private staging directory on {host.label}",
                f"rm -rf {shlex.quote(stage.remote_dir)}",
            )
        )
        actions.append(
            _ssh_action(
                host,
                f"create private staging directory on {host.label}",
                create_remote_dir_command(stage),
            )
        )
        actions.append(
            HostDeployAction(
                kind="upload",
                description=f"upload release bundle to {host.label}",
                argv=tuple(
                    scp_to_argv(
                        local_bundle,
                        host.ssh_target,
                        upload,
                        ssh_args=host.ssh_args,
                        ssh_port=host.ssh_port,
                        compress=False,
                    )
                ),
            )
        )
        actions.append(
            _ssh_action(
                host,
                f"install release binaries on {host.label}",
                _install_bundle_command(host, services_config, stage),
            )
        )
    return HostDeployPlan(actions=tuple(actions), cleanup=tuple(cleanup))


def install_bundle_script(branch: str, upload: str = "-") -> str:
    """The service user's commands that install an uploaded bundle, read from
    `upload`, standard input by default.

    `branch` is the target host's configured branch: the bundle's commit must
    already be on it at origin, so a build host left on another branch cannot
    move this host off it. Every check runs before the checkout or
    `target/release` changes, so a refused bundle leaves the host as it was.
    """
    incoming = INCOMING_DIR
    branch_q = shlex.quote(branch)
    remote_branch_q = shlex.quote(f"origin/{branch}")
    return "\n".join(
        [
            "set -eu",
            f"rm -rf {incoming}",
            f"mkdir -p {incoming} target/release",
            f"tar -xzf {shlex.quote(upload)} -C {incoming}",
            # Verify the manifest before running ldd, advancing git, or moving
            # binaries into target/release. Also require every file in bin/ to
            # be covered so an unlisted binary cannot slip past sha256sum -c.
            f'if [ ! -s {incoming}/SHA256SUMS ]; then',
            '  echo "ship-release: bundle is missing SHA256SUMS" >&2',
            "  exit 1",
            "fi",
            f"(cd {incoming} && sha256sum -c SHA256SUMS && for exe in bin/*; do "
            'if ! awk -v f="$exe" \'$2 == f { found = 1 } END { exit !found }\' SHA256SUMS; then '
            'echo "ship-release: $exe is not listed in SHA256SUMS" >&2; exit 1; fi; '
            "done)",
            f'commit=$(cat {incoming}/COMMIT)',
            # A binary built against a newer glibc than this host has fails
            # only when its service next starts.
            f"for exe in {incoming}/bin/*; do",
            '  missing=$(ldd "$exe" 2>&1 | grep "not found" || true)',
            '  if [ -n "$missing" ]; then',
            '    echo "ship-release: $(basename "$exe") cannot run on this host:" >&2',
            '    echo "$missing" >&2',
            "    exit 1",
            "  fi",
            "done",
            # The checkout must match the binaries, for the scripts and
            # configs services read beside them, and stay on its branch: the
            # bundle's commit must already be on that branch at origin.
            # Fast-forward only: a checkout ahead of the bundle or diverged
            # from it is refused.
            "git fetch --quiet origin",
            f'if [ "$(git symbolic-ref -q --short HEAD)" != {branch_q} ]; then',
            f'  echo "ship-release: checkout is not on branch "{branch_q} >&2',
            "  exit 1",
            "fi",
            f'if ! git merge-base --is-ancestor "$commit" {remote_branch_q}; then',
            f'  echo "ship-release: bundle commit $commit is not on "{remote_branch_q} >&2',
            "  exit 1",
            "fi",
            'git merge --ff-only --quiet "$commit"',
            'if [ "$(git rev-parse HEAD)" != "$commit" ]; then',
            '  echo "ship-release: checkout is at $(git rev-parse --short HEAD), ahead of the bundle\'s $commit" >&2',
            "  exit 1",
            "fi",
            # A rename replaces each binary under a new inode, so a running
            # service keeps the binary it started from.
            f"for exe in {incoming}/bin/*; do",
            '  mv -f "$exe" target/release/',
            "done",
            f"rm -rf {incoming}",
            'echo "installed release binaries for $(git log -1 --format=\'%h %s\')"',
        ]
    )


def execute_release_ship_plan(
    plan: HostDeployPlan,
    *,
    local_bundle: str | Path,
    runner: Runner | None = None,
) -> ReleaseShipResult:
    """Run a release ship plan, recording the downloaded bundle's SHA-256 and
    verifying it has not changed on disk before each target upload."""
    runner = runner or run_checked
    results: list[subprocess.CompletedProcess[str]] = []
    bundle_sha256: str | None = None
    try:
        for action in plan.actions:
            if action.kind == "upload" and bundle_sha256 is not None:
                current = file_sha256(local_bundle)
                if current != bundle_sha256:
                    raise RuntimeError(
                        f"release bundle {local_bundle} changed between download and upload "
                        f"(expected sha256 {bundle_sha256}, got {current})"
                    )
            results.append(runner(list(action.argv)))
            if action.kind == "download":
                bundle_sha256 = file_sha256(local_bundle)
    finally:
        for action in plan.cleanup:
            try:
                runner(list(action.argv))
            except Exception:  # best effort: keep the actions' own error
                pass
    if bundle_sha256 is None:
        raise RuntimeError("release ship plan did not include a download action")
    return ReleaseShipResult(results=tuple(results), bundle_sha256=bundle_sha256)


def _install_bundle_command(
    host: HostDeployConfig, services_config: DeploymentConfig, stage: Staging
) -> str:
    repo = shlex.quote(_repo_path(host, services_config))
    # The SSH user's owner-only staging directory is closed to the service
    # user, so the SSH user opens the bundle and hands it over on stdin.
    install = _as_service_user(
        services_config, f"cd {repo} && {install_bundle_script(host.branch)}"
    ) + f" < {shlex.quote(stage.remote(REMOTE_UPLOAD_NAME))}"
    # The SSH user made the directory, so can remove it, whether or not the
    # install succeeded; the command keeps the install's exit status.
    return with_cleanup(install, f"rm -rf {shlex.quote(stage.remote_dir)}")


def _repo_path(host: HostDeployConfig, services_config: DeploymentConfig) -> str:
    return host.repo_path or services_config.repo_path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="ship-release",
        description=(
            "Build release binaries on one host and install them on others, "
            "without restarting anything. Prints the plan unless --execute."
        ),
    )
    parser.add_argument(
        "--build-host-config", required=True, help="host deployment JSON of the host that builds"
    )
    parser.add_argument(
        "--host-config",
        required=True,
        action="append",
        help="host deployment JSON of a host to install on; repeat for several",
    )
    parser.add_argument(
        "--services-config", required=True, help="production services JSON, in the control repo"
    )
    parser.add_argument(
        "--local-bundle",
        default=DEFAULT_LOCAL_BUNDLE,
        help=f"where the bundle is kept between hosts (default {DEFAULT_LOCAL_BUNDLE})",
    )
    parser.add_argument(
        "--extension-manifest",
        help="path on the build host to an extension repo's Cargo.toml",
    )
    parser.add_argument(
        "--execute",
        action="store_true",
        help="run the SSH/SCP plan; the configs must be committed in the control repo",
    )
    args = parser.parse_args(argv)

    paths = [args.build_host_config, *args.host_config]
    configs = [HostDeployConfig.from_file(path) for path in paths]
    for path, config in zip(paths, configs):
        placeholders = host_config_placeholders(config)
        if placeholders:
            parser.error(f"{path} still has example values; set " + "; ".join(placeholders))
    try:
        control = control_repo.check_deploy_configs(
            [*paths, args.services_config], execute=args.execute
        )
    except ValueError as error:
        parser.error(str(error))
    plan = build_release_ship_plan(
        build_host=configs[0],
        target_hosts=configs[1:],
        services_config=DeploymentConfig.from_file(args.services_config),
        local_bundle=args.local_bundle,
        extension_manifest=args.extension_manifest,
    )
    if args.execute:
        shipped = execute_release_ship_plan(plan, local_bundle=args.local_bundle)
        print(
            json.dumps(
                {
                    "completed_actions": len(shipped.results),
                    "control_repo_commit": control.commit,
                    "bundle_sha256": shipped.bundle_sha256,
                },
                indent=2,
            )
        )
        return 0
    print(json.dumps({**plan.to_dict(), "control_repo": control.to_dict()}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
