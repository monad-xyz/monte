"""Build release binaries on one host and install them on others.

Use a dedicated builder without trading keys, operator logins or research
jobs. The builder is trusted to supply the production binaries.

1. The build host pulls, builds, and stages the binaries, their commit, and
   `SHA256SUMS` over `bin/*`.
2. The builder returns the archive digest over SSH. The control host checks
   the download and each target checks the upload before extraction. The hosts
   never need SSH access to each other.
3. Each target host verifies `SHA256SUMS` (and that every binary in `bin/` is
   listed in it), checks direct library requirements,
   fast-forwards its checkout to the bundle's commit, and renames each binary
   into `target/release`. A running service keeps its old binary until it is
   restarted, exactly as after a build in place. Nothing is restarted.

These checks rely on a trusted builder. Compare binaries with an independent
rebuild to verify the builder's output.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import shlex
import shutil
import subprocess
from typing import Sequence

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

DIGEST_PLACEHOLDER = "__BUILD_HOST_SHA256__"
# Under the checkout's target/, so the service user owns them and a staged
# binary renames into target/release on the same filesystem.
STAGE_DIR = "target/ship-release"
BUNDLE_FILE = "target/ship-release.tar.gz"
INCOMING_DIR = "target/ship-incoming"
# Inside the owner-only staging directory each target host gets.
REMOTE_UPLOAD_NAME = "release.tar.gz"


@dataclass(frozen=True, kw_only=True)
class ReleaseShipPlan(HostDeployPlan):
    local_bundle: Path
    private_directory: Path | None


@dataclass(frozen=True)
class ReleaseShipResult:
    results: tuple[subprocess.CompletedProcess[str], ...]
    bundle_sha256: str


def build_release_ship_plan(
    *,
    build_host: HostDeployConfig,
    target_hosts: Sequence[HostDeployConfig],
    services_config: DeploymentConfig,
    local_bundle: str | None = None,
    staging_token: str | None = None,
    extension_manifest: str | None = None,
) -> ReleaseShipPlan:
    if not target_hosts:
        raise ValueError("at least one target host is required")
    stage = Staging.create(staging_token)
    private_directory = None
    if local_bundle is None:
        private_directory = Path(stage.local_dir)
        local_bundle = str(private_directory / REMOTE_UPLOAD_NAME)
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
                    [
                        f"tar -czf {BUNDLE_FILE} -C {STAGE_DIR} COMMIT SHA256SUMS bin",
                        f"sha256sum {BUNDLE_FILE}",
                    ],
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
    return ReleaseShipPlan(
        actions=tuple(actions), cleanup=tuple(cleanup),
        local_bundle=Path(local_bundle), private_directory=private_directory,
    )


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
            # Verify the manifest before inspecting binaries, advancing git, or moving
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
            'git merge-base --is-ancestor HEAD "$commit" || { echo "ship-release: checkout ahead of the bundle or diverged" >&2; exit 1; }',
            # Inspect ELF metadata without asking the dynamic loader to load it.
            'libs=$(/sbin/ldconfig -p)',
            'libc=$(getconf GNU_LIBC_VERSION | cut -d " " -f 2)',
            f"for exe in {incoming}/bin/*; do",
            '  metadata=$(LC_ALL=C readelf -d -V "$exe") || exit 1',
            r"""  needed=$(printf '%s\n' "$metadata" | sed -n 's/.*(NEEDED).*\[\([^]]*\)\].*/\1/p')""",
            '  for lib in $needed; do',
            r"""    if ! printf '%s\n' "$libs" | awk -v name="$lib" '$1 == name { found = 1 } END { exit !found }'; then""",
            '      echo "ship-release: $(basename "$exe") cannot run on this host: missing $lib" >&2',
            '      exit 1',
            '    fi',
            '  done',
            r"""  required=$(printf '%s\n' "$metadata" | sed -n 's/.*Name: GLIBC_\([0-9.]*\).*/\1/p' | sort -V | tail -1)""",
            '  if [ -n "$required" ] && ! dpkg --compare-versions "$libc" ge "$required"; then',
            '    echo "ship-release: $(basename "$exe") cannot run on this host: needs GLIBC_$required" >&2',
            '    exit 1',
            '  fi',
            "done",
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


def _check_archive(path: Path, expected: str) -> None:
    digest = hashlib.sha256()
    with path.open("rb") as archive:
        for chunk in iter(lambda: archive.read(1024 * 1024), b""):
            digest.update(chunk)
    if digest.hexdigest() != expected:
        raise RuntimeError(f"release bundle {path} does not match the build host digest")


def execute_release_ship_plan(
    plan: ReleaseShipPlan,
    *,
    runner: Runner | None = None,
) -> ReleaseShipResult:
    """Take the expected digest only from the builder's SSH response."""
    runner = runner or run_checked
    results: list[subprocess.CompletedProcess[str]] = []
    if plan.private_directory is not None:
        plan.private_directory.mkdir(mode=0o700)
    try:
        build, download, *targets = plan.actions
        results.append(runner(list(build.argv)))
        line = results[0].stdout.rstrip().split("\n")[-1]
        match = re.fullmatch(r"([0-9a-f]{64})  " + re.escape(BUNDLE_FILE), line)
        if not match:
            raise RuntimeError("build host did not return a valid release bundle SHA-256")
        bundle_sha256 = match.group(1)
        results.append(runner(list(download.argv)))
        _check_archive(plan.local_bundle, bundle_sha256)
        for action in targets:
            argv = list(action.argv)
            if action.kind == "upload":
                _check_archive(plan.local_bundle, bundle_sha256)
            elif action.kind == "ssh":
                argv[-1] = argv[-1].replace(DIGEST_PLACEHOLDER, bundle_sha256)
            results.append(runner(argv))
    finally:
        if plan.private_directory is not None:
            shutil.rmtree(plan.private_directory, ignore_errors=True)
        for action in plan.cleanup:
            try:
                runner(list(action.argv))
            except Exception:  # best effort: keep the actions' own error
                pass
    return ReleaseShipResult(results=tuple(results), bundle_sha256=bundle_sha256)


def _install_bundle_command(
    host: HostDeployConfig, services_config: DeploymentConfig, stage: Staging
) -> str:
    repo = shlex.quote(_repo_path(host, services_config))
    # The SSH user's owner-only staging directory is closed to the service
    # user, so the SSH user opens the bundle and hands it over on stdin.
    verify = f"echo '{DIGEST_PLACEHOLDER}  {stage.remote(REMOTE_UPLOAD_NAME)}' | sha256sum -c -"
    install = verify + " && " + _as_service_user(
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
        help="keep the bundle at a trusted private path (default: temporary private directory)",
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
        shipped = execute_release_ship_plan(plan)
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
