#!/usr/bin/env python3
"""Regression checks for release packaging locks, metadata, and test guards."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
BINARIES = (
    "vtorrent-create-torrent",
    "vtorrent-tracker",
    "vtorrent-adopt-torrent",
)


class ReleasePackagingTests(unittest.TestCase):
    def test_appstream_metadata_matches_linux_bundles(self):
        config_path = ROOT / "vtorrent-tauri/tauri.conf.json"
        config = json.loads(config_path.read_text())
        identifier = config["identifier"]
        product_name = config["productName"]
        version = config["version"]
        metadata = ROOT / "vtorrent-tauri/linux" / f"{identifier}.metainfo.xml"
        self.assertTrue(metadata.is_file(), metadata)
        root = ET.parse(metadata).getroot()
        self.assertEqual(root.attrib.get("type"), "desktop-application")
        self.assertEqual(root.findtext("id"), identifier)
        self.assertEqual(root.findtext("launchable"), f"{product_name}.desktop")
        releases = root.findall("releases/release")
        self.assertIn(version, [release.attrib.get("version") for release in releases])
        for bundle in ("deb", "appimage", "rpm"):
            files = config["bundle"]["linux"][bundle].get("files", {})
            destination = f"/usr/share/metainfo/{metadata.name}"
            self.assertEqual(files.get(destination), f"linux/{metadata.name}")
            self.assertTrue((ROOT / "vtorrent-tauri" / files[destination]).is_file())
        appstream = shutil.which("appstreamcli")
        self.assertIsNotNone(
            appstream, "appstreamcli is required for strict AppStream validation"
        )
        result = subprocess.run(
            [appstream, "validate", "--no-net", "--strict", str(metadata)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_standalone_tools_lock_and_ci_guards(self):
        lock = ROOT / "tools/torrent-tools/Cargo.lock"
        self.assertTrue(lock.is_file())
        self.assertIn('name = "vtorrent-torrent-tools"', lock.read_text())
        gitignore = (ROOT / ".gitignore").read_text()
        self.assertIn("!tools/torrent-tools/Cargo.lock", gitignore)
        release_check = (ROOT / "scripts/release-check.sh").read_text()
        self.assertIn("cargo clippy --locked --all-targets", release_check)
        self.assertIn("cargo test --locked", release_check)
        build = (ROOT / ".github/workflows/build.yml").read_text()
        self.assertIn("cargo test --locked -p vtorrent-torrent --tests", build)
        self.assertIn("cargo clippy --locked --all-targets", build)
        self.assertIn("cargo test --locked", build)
        self.assertIn("cargo clippy --locked --workspace", build)
        self.assertIn("cargo audit --file tools/torrent-tools/Cargo.lock", build)
        self.assertIn("appstreamcli validate-tree --no-net --strict", build)
        self.assertIn('--dir "$PWD/vtorrent-tauri/binaries"', build)
        self.assertIn('--match-elf "$root/usr/lib/vTorrent/binaries"', build)
        self.assertIn("appstream", build)
        self.assertNotIn("if command -v appstreamcli", build)
        nightly = (ROOT / ".github/workflows/nightly.yml").read_text()
        self.assertIn(
            "--test recovery_governance daemon_proof_quota_expires_and_automatic_retry_completes",
            nightly,
        )
        self.assertNotIn(
            "--test process_recovery daemon_proof_quota_expires_and_automatic_retry_completes",
            nightly,
        )
        self.assertGreaterEqual(nightly.count("scripts/run-required-test.sh"), 3)
        package = (ROOT / "scripts/package-desktop.sh").read_text()
        for expected in (
            "verify-desktop-tools.py",
            "io.vtorrent.client.metainfo.xml",
            "expected_arch",
            "appstreamcli validate --no-net --strict",
            "appstreamcli not found",
            'build --bundles deb',
            '"${tauri_args[@]}" -- --locked',
            'tauri_args+=(--target "$CARGO_BUILD_TARGET")',
            'TARGET_SUBDIR="$CARGO_BUILD_TARGET/"',
            'DEB_DIR="$TARGET_DIR/${TARGET_SUBDIR}release/bundle/deb"',
            "sha256sum",
        ):
            self.assertIn(expected, package)
        self.assertNotIn("if command -v appstreamcli", package)
        build_tools = (ROOT / "scripts/build-desktop-torrent-tools.sh").read_text()
        self.assertIn("cargo build --release --locked", build_tools)
        self.assertIn("verify-desktop-tools.py", build_tools)
        self.assertIn("find-python.sh", build_tools)
        release_check = (ROOT / "scripts/release-check.sh").read_text()
        self.assertIn("find-python.sh", release_check)
        self.assertIn("latest_deb()", release_check)
        test_fast = (ROOT / "scripts/test-fast.sh").read_text()
        self.assertNotIn("cargo test -p", test_fast)
        self.assertNotIn("cargo build -p", test_fast)
        for script in (
            "scripts/audit-deps.sh",
            "scripts/desktop-e2e.sh",
            "scripts/interop-qbittorrent.sh",
            "scripts/interop-transmission-seed.sh",
            "scripts/interop-transmission.sh",
        ):
            self.assertIn(
                "ensure-release-lock.sh",
                (ROOT / script).read_text(),
                f"{script} must bootstrap and validate Cargo.lock",
            )
        agents = (ROOT / "AGENTS.md").read_text()
        self.assertIn("cd tools/torrent-tools && cargo test --locked", agents)
        self.assertIn("tools/torrent-tools/Cargo.lock", agents)

    def _fake_cargo(self, body):
        directory = Path(tempfile.mkdtemp(prefix="vtorrent-fake-cargo-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        cargo = directory / "cargo"
        cargo.write_text("#!/bin/sh\n" + body)
        cargo.chmod(0o755)
        return directory

    def _run_required(self, cargo_dir, log=None, runner_temp=None):
        env = dict(os.environ)
        env["PATH"] = f"{cargo_dir}{os.pathsep}{env.get('PATH', '')}"
        if log is not None:
            env["TEST_LOG"] = str(log)
        else:
            env.pop("TEST_LOG", None)
        if runner_temp is not None:
            env["RUNNER_TEMP"] = str(runner_temp)
        return subprocess.run(
            [
                str(ROOT / "scripts/run-required-test.sh"),
                "fixture",
                "required_case",
                "--",
                "test",
            ],
            env=env,
            capture_output=True,
            text=True,
        )

    @unittest.skipIf(os.name == "nt", "ensure-release-lock.sh requires a POSIX shell")
    def test_ensure_release_lock_bootstraps_and_rejects_differences(self):
        directory = Path(tempfile.mkdtemp(prefix="vtorrent-lock-helper-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        (directory / "scripts").mkdir()
        (directory / "release").mkdir()
        shutil.copy2(
            ROOT / "scripts/ensure-release-lock.sh",
            directory / "scripts/ensure-release-lock.sh",
        )
        (directory / "release/Cargo.lock").write_bytes(b"reviewed-lock")
        result = subprocess.run(
            [
                "/bin/bash",
                "-c",
                f'source "{directory}/scripts/ensure-release-lock.sh"',
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((directory / "Cargo.lock").read_bytes(), b"reviewed-lock")
        (directory / "Cargo.lock").write_bytes(b"different-lock")
        result = subprocess.run(
            [
                "/bin/bash",
                "-c",
                f'source "{directory}/scripts/ensure-release-lock.sh"',
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("differs from release/Cargo.lock", result.stderr)

    @unittest.skipIf(os.name == "nt", "find-python.sh requires a POSIX shell")
    def test_find_python_resolves_python_only_path_and_fails_when_missing(self):
        directory = Path(tempfile.mkdtemp(prefix="vtorrent-python-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        python = directory / "python"
        python.write_text("#!/bin/sh\nexit 0\n")
        python.chmod(0o755)
        result = subprocess.run(
            [
                "/bin/bash",
                "-c",
                'source "$1/scripts/find-python.sh"; printf "%s" "$PYTHON"',
                "bash",
                str(ROOT),
            ],
            env={"PATH": str(directory)},
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "python")
        python2_dir = Path(tempfile.mkdtemp(prefix="vtorrent-python2-"))
        self.addCleanup(shutil.rmtree, python2_dir, ignore_errors=True)
        python2 = python2_dir / "python"
        python2.write_text("#!/bin/sh\nif [ \"$1\" = \"-c\" ]; then exit 1; fi\nexit 0\n")
        python2.chmod(0o755)
        result = subprocess.run(
            ["/bin/bash", "-c", f'source "{ROOT}/scripts/find-python.sh"'],
            env={"PATH": str(python2_dir)},
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Python 3 is required", result.stderr)
        result = subprocess.run(
            ["/bin/bash", "-c", f'source "{ROOT}/scripts/find-python.sh"'],
            env={"PATH": str(python2_dir), "PYTHON": str(python2)},
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not a working Python 3 interpreter", result.stderr)
        empty = Path(tempfile.mkdtemp(prefix="vtorrent-no-python-"))
        self.addCleanup(shutil.rmtree, empty, ignore_errors=True)
        result = subprocess.run(
            ["/bin/bash", "-c", f'source "{ROOT}/scripts/find-python.sh"'],
            env={"PATH": str(empty)},
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Python 3 is required", result.stderr)

    @unittest.skipIf(os.name == "nt", "run-required-test.sh requires a POSIX shell")
    def test_required_test_wrapper_rejects_zero_tests_and_failures(self):
        log_dir = Path(tempfile.mkdtemp(prefix="vtorrent-test-log-"))
        self.addCleanup(shutil.rmtree, log_dir, ignore_errors=True)
        runner_temp = Path(tempfile.mkdtemp(prefix="vtorrent-runner-temp-"))
        self.addCleanup(shutil.rmtree, runner_temp, ignore_errors=True)
        log = log_dir / "required-test-fixture.log"
        zero = self._fake_cargo(
            "echo 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n"
        )
        result = self._run_required(zero, log, runner_temp)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not execute and pass", result.stderr)
        self.assertEqual(list(runner_temp.iterdir()), [])
        passing = self._fake_cargo(
            "echo 'test module::required_case ... ok'\n"
            "echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n"
        )
        result = self._run_required(passing, log, runner_temp)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(list(runner_temp.iterdir()), [])
        ansi = self._fake_cargo(
            "printf 'test module::required_case ... \\033[32mok\\033[0m\\n'\n"
            "i=0\n"
            "while [ \"$i\" -lt 5000 ]; do echo 'trailing noise line for pipe buffer test'; i=$((i+1)); done\n"
            "echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n"
        )
        result = self._run_required(ansi, None, runner_temp)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(list(runner_temp.iterdir()), [])
        failed = self._fake_cargo(
            "echo 'test module::required_case ... ok'\n"
            "echo 'test result: FAILED. 0 passed; 1 failed'\n"
            "exit 101\n"
        )
        result = self._run_required(failed, log, runner_temp)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(runner_temp.iterdir()), [])

    def _tool_dir(self, target, mode=0o755):
        directory = Path(tempfile.mkdtemp(prefix="vtorrent-tools-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        for name in BINARIES:
            data = bytearray(0x100)
            arch = target.split("-", 1)[0]
            if "windows" in target:
                data[0:2] = b"MZ"
                struct.pack_into("<I", data, 0x3C, 0x80)
                data[0x80:0x84] = b"PE\0\0"
                machine = {"x86_64": 0x8664, "aarch64": 0xAA64, "i686": 0x014C}[arch]
                struct.pack_into("<H", data, 0x84, machine)
                path = directory / f"{name}.exe"
            elif "apple-darwin" in target:
                data[0:4] = b"\xcf\xfa\xed\xfe"
                cpu = {"x86_64": 0x01000007, "aarch64": 0x0100000C}[arch]
                struct.pack_into("<I", data, 4, cpu)
                path = directory / name
            else:
                data[0:4] = b"\x7fELF"
                data[4] = 2
                data[5] = 1
                machine = {"x86_64": 62, "aarch64": 183}[arch]
                struct.pack_into("<H", data, 18, machine)
                path = directory / name
            path.write_bytes(data)
            path.chmod(mode)
        return directory

    @staticmethod
    def _elf_with_sections(text, rodata, build_id):
        names = b"\0.text\0.rodata\0.note.gnu.build-id\0"
        blob = bytearray(64)

        def append(content):
            while len(blob) % 8:
                blob.append(0)
            offset = len(blob)
            blob.extend(content)
            return offset, len(content)

        shstr_off, shstr_size = append(names)
        text_off, text_size = append(text)
        rodata_off, rodata_size = append(rodata)
        build_off, build_size = append(build_id)
        while len(blob) % 8:
            blob.append(0)
        shoff = len(blob)
        blob.extend(bytes(5 * 64))
        blob[0:4] = b"\x7fELF"
        blob[4] = 2
        blob[5] = 1
        struct.pack_into("<H", blob, 18, 62)
        struct.pack_into("<Q", blob, 0x28, shoff)
        struct.pack_into("<H", blob, 0x3A, 64)
        struct.pack_into("<H", blob, 0x3C, 5)
        struct.pack_into("<H", blob, 0x3E, 4)
        sections = [
            (1, 1, text_off, text_size),
            (7, 1, rodata_off, rodata_size),
            (15, 7, build_off, build_size),
            (0, 3, shstr_off, shstr_size),
        ]
        for index, (name, section_type, offset, size) in enumerate(sections, 1):
            header = shoff + index * 64
            struct.pack_into("<I", blob, header, name)
            struct.pack_into("<I", blob, header + 4, section_type)
            struct.pack_into("<Q", blob, header + 0x18, offset)
            struct.pack_into("<Q", blob, header + 0x20, size)
        return bytes(blob)

    def _elf_tool_dir(self, text=b"text-section", rodata=b"rodata-section"):
        directory = Path(tempfile.mkdtemp(prefix="vtorrent-elf-tools-"))
        self.addCleanup(shutil.rmtree, directory, ignore_errors=True)
        for name in BINARIES:
            data = self._elf_with_sections(text, rodata, b"build-id")
            path = directory / name
            path.write_bytes(data)
            path.chmod(0o755)
        return directory

    @unittest.skipIf(os.name == "nt", "POSIX executable mode checks require Unix")
    def test_verify_desktop_tools_checks_format_mode_and_hashes(self):
        script = str(ROOT / "scripts/verify-desktop-tools.py")
        for target, mode in [
            ("x86_64-unknown-linux-gnu", 0o755),
            ("x86_64-apple-darwin", 0o755),
            ("aarch64-pc-windows-msvc", 0o644),
        ]:
            directory = self._tool_dir(target, mode=mode)
            result = subprocess.run(
                [sys.executable, script, "--dir", str(directory), "--target", target],
                capture_output=True,
                text=True,
            )
            self.assertEqual(result.returncode, 0, target + result.stderr)
        linux = self._tool_dir("x86_64-unknown-linux-gnu")
        result = subprocess.run(
            [
                sys.executable,
                script,
                "--dir",
                str(linux),
                "--target",
                "aarch64-unknown-linux-gnu",
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        one = next(linux.iterdir())
        one.chmod(0o644)
        result = subprocess.run(
            [
                sys.executable,
                script,
                "--dir",
                str(linux),
                "--target",
                "x86_64-unknown-linux-gnu",
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        one.chmod(0o755)
        other = self._tool_dir("x86_64-unknown-linux-gnu")
        result = subprocess.run(
            [
                sys.executable,
                script,
                "--dir",
                str(linux),
                "--target",
                "x86_64-unknown-linux-gnu",
                "--match",
                str(other),
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        next(other.iterdir()).write_bytes(b"changed")
        result = subprocess.run(
            [
                sys.executable,
                script,
                "--dir",
                str(linux),
                "--target",
                "x86_64-unknown-linux-gnu",
                "--match",
                str(other),
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)

        staged = self._elf_tool_dir()
        packaged = self._elf_tool_dir()
        for path in packaged.iterdir():
            data = bytearray(path.read_bytes())
            data.extend(b"rpath-patched")
            path.write_bytes(bytes(data))
        result = subprocess.run(
            [
                sys.executable,
                script,
                "--dir",
                str(staged),
                "--target",
                "x86_64-unknown-linux-gnu",
                "--match-elf",
                str(packaged),
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        staged_sha = hashlib.sha256(
            (staged / "vtorrent-create-torrent").read_bytes()
        ).hexdigest()
        packaged_sha = hashlib.sha256(
            (packaged / "vtorrent-create-torrent").read_bytes()
        ).hexdigest()
        self.assertIn(f"staged-sha256={staged_sha}", result.stdout)
        self.assertIn(f"packaged-sha256={packaged_sha}", result.stdout)
        stale = self._elf_tool_dir(text=b"different-text")
        result = subprocess.run(
            [
                sys.executable,
                script,
                "--dir",
                str(staged),
                "--target",
                "x86_64-unknown-linux-gnu",
                "--match-elf",
                str(stale),
            ],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
