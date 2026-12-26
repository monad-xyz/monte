from __future__ import annotations

import contextlib
import dataclasses
import hashlib
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from monte._hashing import file_sha256
from monte.deployment.hosts import HostDeployConfig
from monte.deployment.release_ship import (
    build_release_ship_plan,
    execute_release_ship_plan,
    install_bundle_script,
    main,
)
from monte.deployment.services import DeploymentConfig

SERVICES = {
    "repo_path": "/srv/monte", "colo": "fal",
    "user": "monte",
    "group": "monte",
    "market_data_root": "/data/market_data",
    "catalog_root": "/data/catalog",
    "rclone_remote": "remote:bucket",
    "rclone_config_path": "/etc/monte/rclone.conf",
}


def _service_user_command(command: str) -> str:
    argv = shlex.split(command)
    if argv[:6] != ["sudo", "-u", "monte", "-H", "sh", "-c"] or len(argv) != 7:
        raise AssertionError(f"not run as monte: {command}")
    return argv[6]


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
        env={
            **os.environ,
            "GIT_AUTHOR_NAME": "t",
            "GIT_AUTHOR_EMAIL": "t@example.com",
            "GIT_COMMITTER_NAME": "t",
            "GIT_COMMITTER_EMAIL": "t@example.com",
        },
    ).stdout.strip()


class ReleaseShipPlanTests(unittest.TestCase):
    def test_builds_once_and_installs_on_each_target(self) -> None:
        services = DeploymentConfig.from_dict(SERVICES)
        build = HostDeployConfig.from_dict(
            {"host": "build.example", "ssh_args": ["-o", "BatchMode=yes"], "rust_toolchain": "1.95.0"}
        )
        targets = [
            # A config read from the control repo has its folder's alias.
            dataclasses.replace(
                HostDeployConfig.from_dict({"host": "prod-a.example", "ssh_port": 2222}),
                name="fal0",
            ),
            HostDeployConfig.from_dict(
                {"host": "prod-b.example", "ssh_user": "ops", "branch": "release"}
            ),
        ]

        plan = build_release_ship_plan(
            build_host=build,
            target_hosts=targets,
            services_config=services,
            local_bundle="/tmp/bundle.tar.gz",
            staging_token="test",
        )

        self.assertEqual(
            [(action.kind, action.description) for action in plan.actions],
            [
                ("ssh", "build and stage release binaries on build.example"),
                ("download", "download release bundle from build.example"),
                ("ssh", "create private staging directory on fal0 (prod-a.example)"),
                ("upload", "upload release bundle to fal0 (prod-a.example)"),
                ("ssh", "install release binaries on fal0 (prod-a.example)"),
                ("ssh", "create private staging directory on prod-b.example"),
                ("upload", "upload release bundle to prod-b.example"),
                ("ssh", "install release binaries on prod-b.example"),
            ],
        )
        build_ssh = plan.actions[0].argv
        self.assertEqual(build_ssh[:4], ("ssh", "-o", "BatchMode=yes", "root@build.example"))
        # Both the build and the bundle are the service user's, which owns
        # the checkout and its target/.
        build_part, bundle_part = build_ssh[-1].split(" && sudo -u monte", 1)
        build_inner = _service_user_command(build_part)
        self.assertIn("rustup default 1.95.0", build_inner)
        self.assertIn(
            "scripts/deployment/build-release.sh --pull --stage /srv/monte/target/ship-release",
            build_inner,
        )
        bundle_inner = _service_user_command("sudo -u monte" + bundle_part)
        self.assertIn(
            "tar -czf target/ship-release.tar.gz -C target/ship-release COMMIT SHA256SUMS bin",
            bundle_inner,
        )

        self.assertEqual(
            plan.actions[1].argv,
            (
                "scp", "-o", "BatchMode=yes",
                "root@build.example:/srv/monte/target/ship-release.tar.gz",
                "/tmp/bundle.tar.gz",
            ),
        )
        # The upload goes into an owner-only directory made fresh for it,
        # not a fixed path another account could create first.
        self.assertEqual(
            plan.actions[2].argv,
            ("ssh", "-p", "2222", "root@prod-a.example", "mkdir -m 0700 /tmp/monte-deploy-test"),
        )
        self.assertEqual(
            plan.actions[3].argv,
            (
                "scp", "-P", "2222", "/tmp/bundle.tar.gz",
                "root@prod-a.example:/tmp/monte-deploy-test/release.tar.gz",
            ),
        )
        install = plan.actions[4].argv
        self.assertEqual(install[:4], ("ssh", "-p", "2222", "root@prod-a.example"))
        self.assertTrue(
            install[-1].endswith("; status=$?; rm -rf /tmp/monte-deploy-test; exit $status")
        )
        # The service user cannot open the SSH user's directory, so it reads
        # the bundle on stdin.
        as_service_user, redirect = (
            install[-1].split("; status=$?", 1)[0].removeprefix("(").removesuffix(")")
            .rsplit(" < ", 1)
        )
        self.assertEqual(redirect, "/tmp/monte-deploy-test/release.tar.gz")
        self.assertEqual(
            _service_user_command(as_service_user.split("sha256sum -c - && ", 1)[1]),
            "cd /srv/monte && " + install_bundle_script("main"),
        )
        self.assertIn("tar -xzf - -C target/ship-incoming", install_bundle_script("main"))
        # A run that stops between upload and install still removes each.
        self.assertEqual(
            [(action.argv[-2], action.argv[-1]) for action in plan.cleanup],
            [
                ("root@prod-a.example", "rm -rf /tmp/monte-deploy-test"),
                ("ops@prod-b.example", "rm -rf /tmp/monte-deploy-test"),
            ],
        )
        self.assertEqual(plan.actions[7].argv[1], "ops@prod-b.example")
        # Each target checks the bundle against its own configured branch.
        self.assertEqual(
            _service_user_command(
                plan.actions[7].argv[-1].split("sha256sum -c - && ", 1)[1].split("; status=$?", 1)[0]
                .removeprefix("(").removesuffix(")").rsplit(" < ", 1)[0]
            ),
            "cd /srv/monte && " + install_bundle_script("release"),
        )

    def test_requires_a_target_host(self) -> None:
        with self.assertRaisesRegex(ValueError, "target host"):
            build_release_ship_plan(
                build_host=HostDeployConfig.from_dict({"host": "build.example"}),
                target_hosts=[],
                services_config=DeploymentConfig.from_dict(SERVICES),
            )

    def test_main_prints_plan_and_refuses_example_configs(self) -> None:
        with TemporaryDirectory() as tmp, patch.dict(os.environ, {"MONTE_CONTROL_REPO": tmp}):
            root = Path(tmp)
            (root / "services.json").write_text(json.dumps(SERVICES))
            (root / "build.json").write_text(json.dumps({"host": "build.example"}))
            (root / "prod.json").write_text(json.dumps({"host": "prod.example"}))
            (root / "example.json").write_text(json.dumps({"host": "203.0.113.10"}))
            common = ["--services-config", str(root / "services.json"), "--build-host-config", str(root / "build.json")]

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(main([*common, "--host-config", str(root / "prod.json")]), 0)
            self.assertEqual(len(json.loads(out.getvalue())["actions"]), 5)

            with contextlib.redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit):
                main([*common, "--host-config", str(root / "example.json")])
            self.assertIn("documentation address", err.getvalue())

            # Executing needs the configs committed in the control repo.
            with contextlib.redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit):
                main([*common, "--host-config", str(root / "prod.json"), "--execute"])
            self.assertIn("is not a git repository with a commit", err.getvalue())

            with TemporaryDirectory() as other, patch.dict(os.environ, {"MONTE_CONTROL_REPO": other}):
                with contextlib.redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit):
                    main([*common, "--host-config", str(root / "prod.json")])
                self.assertIn("is not in the control repo", err.getvalue())


@unittest.skipUnless(shutil.which("readelf"), "needs readelf")
class InstallBundleScriptTests(unittest.TestCase):
    """Run the install script against a real checkout and bundle."""

    def setUp(self) -> None:
        self._tmp = TemporaryDirectory()
        root = Path(self._tmp.name)
        self.origin = root / "origin"
        self.origin.mkdir()
        _git(self.origin, "init", "-q", "-b", "main")
        (self.origin / "file").write_text("one\n")
        _git(self.origin, "add", "file")
        _git(self.origin, "commit", "-qm", "one")
        self.first = _git(self.origin, "rev-parse", "HEAD")
        (self.origin / "file").write_text("two\n")
        _git(self.origin, "commit", "-qam", "two")
        self.second = _git(self.origin, "rev-parse", "HEAD")
        # Ahead of main at origin, but not on it.
        _git(self.origin, "checkout", "-qb", "feature")
        (self.origin / "file").write_text("feature\n")
        _git(self.origin, "commit", "-qam", "feature")
        self.feature = _git(self.origin, "rev-parse", "HEAD")
        _git(self.origin, "checkout", "-q", "main")

        self.checkout = root / "checkout"
        _git(root, "clone", "-q", str(self.origin), str(self.checkout))
        _git(self.checkout, "reset", "-q", "--hard", self.first)
        release = self.checkout / "target" / "release"
        release.mkdir(parents=True)
        (release / "monte_bot").write_text("old")
        (release / "untouched").write_text("keep")
        self.bundle = root / "bundle.tar.gz"
        self.fake_bin = root / "fake-bin"
        self.fake_bin.mkdir()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _write_bundle(
        self,
        commit: str,
        *,
        executable: Path | None = None,
        include_sha256sums: bool = True,
        sha256sums_override: str | None = None,
        extra_unlisted_binary: str | None = None,
    ) -> None:
        stage = Path(self._tmp.name) / "stage"
        shutil.rmtree(stage, ignore_errors=True)
        (stage / "bin").mkdir(parents=True)
        (stage / "COMMIT").write_text(commit + "\n")
        # A real dynamic executable, so readelf sees actual dependencies.
        bot = stage / "bin" / "monte_bot"
        shutil.copy(executable or shutil.which("true"), bot)
        if include_sha256sums:
            manifest = (
                sha256sums_override
                if sha256sums_override is not None
                else f"{file_sha256(bot)}  bin/monte_bot\n"
            )
            (stage / "SHA256SUMS").write_text(manifest)
        if extra_unlisted_binary is not None:
            shutil.copy(shutil.which("true"), stage / "bin" / extra_unlisted_binary)
        with tarfile.open(self.bundle, "w:gz") as tar:
            tar.add(stage / "COMMIT", "COMMIT")
            if include_sha256sums:
                tar.add(stage / "SHA256SUMS", "SHA256SUMS")
            tar.add(stage / "bin", "bin")

    def _install(self) -> subprocess.CompletedProcess[str]:
        # As the plan runs it: the bundle on stdin.
        with self.bundle.open("rb") as bundle:
            return subprocess.run(
                ["sh", "-c", install_bundle_script("main")],
                cwd=self.checkout,
                stdin=bundle,
                capture_output=True,
                text=True,
                env={**os.environ, "PATH": f"{self.fake_bin}:{os.environ['PATH']}"},
            )

    def _release(self, name: str) -> Path:
        return self.checkout / "target" / "release" / name

    def test_fast_forwards_and_renames_binaries_into_place(self) -> None:
        self._write_bundle(self.second)
        old_inode = self._release("monte_bot").stat().st_ino

        result = self._install()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("installed release binaries for", result.stdout)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.second)
        installed = self._release("monte_bot")
        self.assertEqual(installed.read_bytes(), Path(shutil.which("true")).read_bytes())
        self.assertNotEqual(installed.stat().st_ino, old_inode)
        self.assertEqual(self._release("untouched").read_text(), "keep")
        self.assertFalse((self.checkout / "target" / "ship-incoming").exists())

    def test_refuses_bundle_missing_sha256sums(self) -> None:
        self._write_bundle(self.second, include_sha256sums=False)

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing SHA256SUMS", result.stderr)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual(self._release("monte_bot").read_text(), "old")

    def test_refuses_bundle_with_mismatched_sha256sum(self) -> None:
        self._write_bundle(
            self.second,
            sha256sums_override=("0" * 64) + "  bin/monte_bot\n",
        )

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("FAILED", result.stdout + result.stderr)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual(self._release("monte_bot").read_text(), "old")

    def test_refuses_bundle_with_unlisted_binary(self) -> None:
        self._write_bundle(self.second, extra_unlisted_binary="sneaky_bin")

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bin/sneaky_bin is not listed in SHA256SUMS", result.stderr)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual(self._release("monte_bot").read_text(), "old")
        self.assertFalse(self._release("sneaky_bin").exists())

    def test_refuses_a_checkout_ahead_of_the_bundle(self) -> None:
        _git(self.checkout, "reset", "-q", "--hard", self.second)
        self._write_bundle(self.first)

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ahead of the bundle", result.stderr)
        self.assertEqual(self._release("monte_bot").read_text(), "old")

    def test_refuses_a_bundle_not_on_the_hosts_branch(self) -> None:
        # A fast-forward to it would succeed: it is a descendant of main.
        self._write_bundle(self.feature)

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"bundle commit {self.feature} is not on origin/main", result.stderr)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual(self._release("monte_bot").read_text(), "old")

    def test_refuses_a_checkout_on_another_branch(self) -> None:
        _git(self.checkout, "checkout", "-qb", "scratch")
        self._write_bundle(self.second)

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checkout is not on branch main", result.stderr)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual(self._release("monte_bot").read_text(), "old")

    @unittest.skipUnless(shutil.which("cc"), "needs a C compiler")
    def test_refuses_unavailable_library_version_before_updating_checkout_or_binaries(self) -> None:
        # Link against a build-only version of a library present on the target.
        # The archive and the SONAME are valid, but the target lacks this version.
        root = Path(self._tmp.name)
        (root / "library.c").write_text("int example(void) { return 0; }\n")
        (root / "versions.map").write_text("GLIBCXX_3.4.99 { global: example; };\n")
        (root / "program.c").write_text("int example(void); int main(void) { return example(); }\n")
        subprocess.run(
            ["cc", "-shared", "-fPIC", "-Wl,-soname,libstdc++.so.6", "-Wl,--version-script=versions.map",
             "-o", "library.so", "library.c"],
            cwd=root, check=True,
        )
        subprocess.run(["cc", "program.c", "./library.so", "-o", "program"], cwd=root, check=True)
        self._write_bundle(self.second, executable=root / "program")

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("libstdc++.so.6", result.stderr)
        self.assertIn("GLIBCXX_3.4.99", result.stderr)
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual((self.checkout / "file").read_text(), "one\n")
        self.assertEqual(self._release("monte_bot").read_bytes(), b"old")
        self.assertEqual(self._release("untouched").read_bytes(), b"keep")

    def test_refuses_a_binary_this_host_cannot_link(self) -> None:
        self._write_bundle(self.second)
        fake_readelf = self.fake_bin / "readelf"
        readelf = shlex.quote(shutil.which("readelf"))
        fake_readelf.write_text(
            "#!/bin/sh\n"
            'if [ "$2" = target/ship-incoming/bin/monte_bot ]; then\n'
            f"""  {readelf} "$@" | sed 's/Name: GLIBC_[0-9.]*/Name: GLIBC_2.99/g'\n"""
            f'else exec {readelf} "$@"; fi\n'
        )
        fake_readelf.chmod(0o755)

        result = self._install()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("monte_bot cannot run on this host", result.stderr)
        self.assertIn("GLIBC_2.99", result.stderr)
        # Refused before the checkout or any binary changed.
        self.assertEqual(_git(self.checkout, "rev-parse", "HEAD"), self.first)
        self.assertEqual(self._release("monte_bot").read_text(), "old")


@unittest.skipIf(os.geteuid() == 0, "build-release.sh refuses root")
class BuildReleaseStageTests(unittest.TestCase):
    """Run build-release.sh's checkout check with a fake cargo."""

    def setUp(self) -> None:
        self._tmp = TemporaryDirectory()
        root = Path(self._tmp.name)
        self.repo = root / "repo"
        script = self.repo / "scripts" / "deployment" / "build-release.sh"
        script.parent.mkdir(parents=True)
        shutil.copy(
            Path(__file__).resolve().parents[1] / "scripts" / "deployment" / "build-release.sh",
            script,
        )
        (self.repo / "crates").mkdir()
        (self.repo / "crates" / "lib.rs").write_text("")
        (self.repo / "Cargo.toml").write_text("")
        (self.repo / "README.md").write_text("")
        _git(self.repo, "init", "-q", "-b", "main")
        _git(self.repo, "add", ".")
        _git(self.repo, "commit", "-qm", "init")
        self.home = root / "home"
        cargo = self.home / ".cargo" / "bin" / "cargo"
        cargo.parent.mkdir(parents=True)
        # Reports no artifacts, so a check that passes fails at staging.
        cargo.write_text("#!/bin/sh\nexit 0\n")
        cargo.chmod(0o755)
        self.script = script

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _stage(self, *extra_args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(self.script), *extra_args, "--stage", str(Path(self._tmp.name) / "stage")],
            capture_output=True,
            text=True,
            env={**os.environ, "HOME": str(self.home)},
        )

    def _init_extension_repo(self) -> Path:
        ext = Path(self._tmp.name) / "ext"
        (ext / "src").mkdir(parents=True)
        (ext / "src" / "lib.rs").write_text("")
        (ext / "Cargo.toml").write_text("")
        (ext / "README.md").write_text("")
        _git(ext, "init", "-q", "-b", "main")
        _git(ext, "add", ".")
        _git(ext, "commit", "-qm", "init ext")
        return ext

    def test_refuses_an_untracked_file_binaries_are_built_from(self) -> None:
        (self.repo / "crates" / "scratch.rs").write_text("fn main() {}")

        result = self._stage()

        self.assertEqual(result.returncode, 1)
        self.assertIn("uncommitted changes", result.stderr)

    def test_refuses_local_cargo_config_when_staging(self) -> None:
        (self.repo / ".cargo").mkdir()
        (self.repo / ".cargo/config.toml").write_text("[build]\n")
        result = self._stage()
        self.assertEqual(result.returncode, 1)
        self.assertIn("uncommitted changes", result.stderr)

    def test_refuses_a_tracked_change_anywhere(self) -> None:
        (self.repo / "README.md").write_text("changed")

        result = self._stage()

        self.assertEqual(result.returncode, 1)
        self.assertIn("uncommitted changes", result.stderr)

    def test_allows_an_untracked_file_outside_the_sources(self) -> None:
        (self.repo / "notes.txt").write_text("research")

        result = self._stage()

        self.assertNotIn("uncommitted changes", result.stderr)
        self.assertIn("cargo reported no binaries to stage", result.stderr)

    def test_refuses_dirty_extension_repo_when_staging(self) -> None:
        ext = self._init_extension_repo()
        (ext / "Cargo.toml").write_text("# dirty\n")

        result = self._stage("--extension-manifest", str(ext / "Cargo.toml"))

        self.assertEqual(result.returncode, 1)
        self.assertIn("extension repo with uncommitted changes", result.stderr)

    def test_refuses_untracked_source_file_in_extension_repo_when_staging(self) -> None:
        ext = self._init_extension_repo()
        (ext / "src" / "extra.rs").write_text("pub fn f() {}\n")

        result = self._stage("--extension-manifest", str(ext / "Cargo.toml"))

        self.assertEqual(result.returncode, 1)
        self.assertIn("extension repo with uncommitted changes", result.stderr)

    def test_allows_untracked_non_source_file_in_extension_repo_when_staging(self) -> None:
        ext = self._init_extension_repo()
        (ext / "notes.txt").write_text("research\n")

        result = self._stage("--extension-manifest", str(ext / "Cargo.toml"))

        self.assertNotIn("uncommitted changes", result.stderr)
        self.assertIn("produced no binaries", result.stderr)

    def test_all_extension_builds_and_artifact_queries_use_the_lockfile(self) -> None:
        ext = self._init_extension_repo()
        binary = ext / "example"
        binary.write_bytes(b"example")
        binary.chmod(0o755)
        cargo = self.home / ".cargo" / "bin" / "cargo"
        cargo.write_text(
            "#!/bin/sh\n"
            'echo "$*" >> "$HOME/commands"\n'
            f"""echo '{{"executable":"{binary}"}}'\n"""
        )
        result = self._stage("--extension-manifest", str(ext / "Cargo.toml"))
        self.assertEqual(result.returncode, 0, result.stderr)
        builds = [
            line.split() for line in (self.home / "commands").read_text().splitlines()
            if "--manifest-path" in line
        ]
        self.assertEqual(len(builds), 3)
        for args in builds:
            self.assertIn("--locked", args)

    def test_stage_writes_commit_and_verifiable_sha256sums(self) -> None:
        built_dir = self.repo / "target" / "release"
        built_dir.mkdir(parents=True)
        bot = built_dir / "monte_bot"
        bot.write_bytes(b"fake-bot-binary")
        bot.chmod(0o755)
        cargo = self.home / ".cargo" / "bin" / "cargo"
        cargo.write_text(
            "#!/bin/sh\n"
            'for arg in "$@"; do\n'
            '  if [ "$arg" = "--message-format=json-render-diagnostics" ]; then\n'
            f'    printf \'{{"executable":"{bot}"}}\\n\'\n'
            "  fi\n"
            "done\n"
        )
        cargo.chmod(0o755)

        result = self._stage()

        self.assertEqual(result.returncode, 0, result.stderr)
        stage_dir = Path(self._tmp.name) / "stage"
        self.assertEqual(
            (stage_dir / "COMMIT").read_text().strip(),
            _git(self.repo, "rev-parse", "HEAD"),
        )
        sums_path = stage_dir / "SHA256SUMS"
        self.assertEqual(
            sums_path.read_text(),
            f"{file_sha256(bot)}  bin/monte_bot\n",
        )
        check = subprocess.run(
            ["sha256sum", "-c", "SHA256SUMS"],
            cwd=stage_dir,
            capture_output=True,
            text=True,
        )
        self.assertEqual(check.returncode, 0, check.stderr)


class ExecuteReleaseShipPlanTests(unittest.TestCase):
    def test_private_download_refuses_wrong_bytes_and_cleans_up(self) -> None:
        plan = build_release_ship_plan(
            build_host=HostDeployConfig.from_dict({"host": "build.example"}),
            target_hosts=[HostDeployConfig.from_dict({"host": "prod.example"})],
            services_config=DeploymentConfig.from_dict(SERVICES),
        )
        self.assertFalse(plan.local_bundle.parent.exists())

        def runner(argv):
            if argv[0] == "scp":
                self.assertEqual(argv[-1], str(plan.local_bundle))
                self.assertEqual(plan.local_bundle.parent.stat().st_mode & 0o777, 0o700)
                plan.local_bundle.write_bytes(b"unexpected")
            return subprocess.CompletedProcess(argv, 0, stdout="0" * 64 + "  target/ship-release.tar.gz\n")

        with self.assertRaisesRegex(RuntimeError, "build host digest"):
            execute_release_ship_plan(plan, runner=runner)
        self.assertFalse(plan.local_bundle.parent.exists())

    def test_records_bundle_sha256_and_verifies_before_each_upload(self) -> None:
        services = DeploymentConfig.from_dict(SERVICES)
        build = HostDeployConfig.from_dict({"host": "build.example"})
        targets = [
            HostDeployConfig.from_dict({"host": "prod-a.example"}),
            HostDeployConfig.from_dict({"host": "prod-b.example"}),
        ]
        with TemporaryDirectory() as tmp:
            bundle = Path(tmp) / "release.tar.gz"
            plan = build_release_ship_plan(
                build_host=build,
                target_hosts=targets,
                services_config=services,
                local_bundle=str(bundle),
                staging_token="exec",
            )
            seen: list[list[str]] = []

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                seen.append(argv)
                if argv[0] == "scp" and argv[-1] == str(bundle):
                    bundle.write_bytes(b"downloaded-bundle-bytes")
                digest = hashlib.sha256(b"downloaded-bundle-bytes").hexdigest()
                return subprocess.CompletedProcess(argv, 0, stdout=f"build log\n{digest}  target/ship-release.tar.gz\n")

            shipped = execute_release_ship_plan(plan, runner=fake_runner)

            self.assertEqual(shipped.bundle_sha256, file_sha256(bundle))
            for index in (4, 7):
                command = seen[index][-1]
                self.assertLess(command.index(shipped.bundle_sha256), command.index("sha256sum -c -"))
                self.assertLess(command.index("sha256sum -c -"), command.index("tar -xzf"))
            self.assertEqual(len(shipped.results), len(plan.actions))
            self.assertEqual(len(seen), len(plan.actions) + len(plan.cleanup))

    def test_refuses_upload_when_local_bundle_changes_after_download(self) -> None:
        services = DeploymentConfig.from_dict(SERVICES)
        build = HostDeployConfig.from_dict({"host": "build.example"})
        targets = [
            HostDeployConfig.from_dict({"host": "prod-a.example"}),
            HostDeployConfig.from_dict({"host": "prod-b.example"}),
        ]
        with TemporaryDirectory() as tmp:
            bundle = Path(tmp) / "release.tar.gz"
            plan = build_release_ship_plan(
                build_host=build,
                target_hosts=targets,
                services_config=services,
                local_bundle=str(bundle),
                staging_token="tamper",
            )
            cleanup_ran: list[list[str]] = []

            def fake_runner(argv: list[str]) -> subprocess.CompletedProcess[str]:
                if argv[0] == "scp" and argv[-1] == str(bundle):
                    bundle.write_bytes(b"original-bundle")
                elif argv[0] == "ssh" and "mkdir -m 0700" in argv[-1]:
                    # Simulate tampering with the local bundle before upload.
                    stamp = bundle.stat().st_mtime_ns
                    bundle.write_bytes(b"modified-bundle")
                    os.utime(bundle, ns=(stamp, stamp))
                elif argv[0] == "ssh" and "rm -rf /tmp/monte-deploy-tamper" in argv[-1]:
                    cleanup_ran.append(argv)
                digest = hashlib.sha256(b"original-bundle").hexdigest()
                return subprocess.CompletedProcess(argv, 0, stdout=f"build log\n{digest}  target/ship-release.tar.gz\n")

            with self.assertRaisesRegex(RuntimeError, "build host digest"):
                execute_release_ship_plan(plan, runner=fake_runner)
            self.assertEqual(len(cleanup_ran), 2)


if __name__ == "__main__":
    unittest.main()
