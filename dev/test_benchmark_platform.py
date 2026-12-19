import io
import json
from argparse import Namespace
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

import benchmark_platform as bench


class PlatformBenchmarkTests(unittest.TestCase):
    def test_explicit_mode_requires_real_platform(self):
        for system, mode in bench.MODES.items():
            self.assertEqual(bench.native_mode('auto', system), mode)
            self.assertEqual(bench.native_mode(mode, system), mode)
            for other in set(bench.MODES.values()) - {mode}:
                with self.assertRaises(ValueError):
                    bench.native_mode(other, system)
        with self.assertRaises(ValueError):
            bench.native_mode('auto', 'other')

    def test_mac_pin_refuses_other_hosts_in_auto_and_explicit_modes(self):
        with tempfile.TemporaryDirectory() as tmp:
            pin = Path(tmp)/'local.sha256'
            pin.write_text('a'*64 + '\n', encoding='ascii')
            with patch.object(bench, 'mac_host_digest', return_value='a'*64):
                self.assertEqual(bench.check_mac_pin(bench.native_mode('auto', 'Darwin'), pin), 'a'*64)
                with self.assertRaises(ValueError):
                    bench.check_mac_pin(bench.native_mode('auto', 'Linux'), pin)
            with patch.object(bench, 'mac_host_digest', return_value='b'*64):
                for mode in ('auto','macos'):
                    with self.assertRaises(ValueError):
                        bench.check_mac_pin(bench.native_mode(mode,'Darwin'), pin)

    def test_native_windows_and_mac_guard_precedes_scratch_and_cargo(self):
        x64 = dict(mode='windows', arch='AMD64', python_platform='win-amd64',
                   windows_machine={'process': 0, 'native': 0x8664})
        arm = dict(mode='windows', arch='ARM64', python_platform='win-arm64',
                   windows_machine={'process': 0, 'native': 0xaa64})
        for safe in (x64, arm, {'mode': 'macos', 'sysctl.proc_translated': 0}):
            bench.require_native_process(safe)
        refused = [
            dict(x64, windows_machine={'unavailable': 'IsWow64Process2 missing'}),
            dict(x64, windows_machine={'process': 0x8664, 'native': 0xaa64}),
            dict(x64, windows_machine={'process': 0, 'native': 0xaa64}),
            dict(arm, python_platform='win-amd64'),
            dict(arm, windows_machine={'process': 0, 'native': 0}),
            {'mode': 'macos', 'sysctl.proc_translated': 1},
            {'mode': 'macos', 'sysctl.proc_translated': None},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            args = Namespace(mode='auto', pairs=1, jobs=1, repo=Path(tmp)/'missing',
                             output=Path(tmp)/'must-not-exist', mac_host_pin=None)
            for host in refused:
                system = 'Windows' if host['mode'] == 'windows' else 'Darwin'
                with self.subTest(host=host), patch.object(bench.platform, 'system', return_value=system), \
                        patch.object(bench, 'host_info', return_value=host), patch.object(bench, 'tools_for') as cargo:
                    with self.assertRaisesRegex(ValueError, 'native (Windows|macOS) process required'):
                        bench.run(args)
                    self.assertFalse(args.output.exists())
                    cargo.assert_not_called()

    def test_accuracy_binds_file_span_target_and_native_diagnostic(self):
        target = Path('scratch/dev/path-consumer/src/main.rs').resolve()
        span = {'is_primary':True, 'file_name':r'src\main.rs', 'byte_start':20, 'byte_end':24}
        hint = {**span, 'is_primary':False, 'suggested_replacement':'text'}
        error = {'target':{'name':'strfence-path-consumer', 'src_path':str(target)},
                 'message':{'code':{'code':'E0599'}, 'spans':[span], 'children':[{'spans':[hint]}]}}
        self.assertEqual(bench.reported_fault([error], (20,24), target), (True,True))
        hint['suggested_replacement'] = 'other'
        self.assertEqual(bench.reported_fault([error], (20,24), target), (True,False))
        self.assertFalse(bench.reported_fault([error], (20,24), target.with_suffix('.c'))[0])
        span['file_name'] = 'another/src/main.rs'
        self.assertFalse(bench.reported_fault([error], (20,24), target)[0])
        self.assertEqual(bench.reported_fault([error,error], (20,24), target), (False,False))

    def test_cargo_stream_recorder_separates_error_arrival_and_exit(self):
        # This exercises the portable pipe, without representing a Cargo build.
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            message = {'reason':'compiler-message', 'message':{'level':'error'}}
            terminal = {'reason':'build-finished', 'success':False}
            (root/'build').write_text(
                'import sys, time\n'
                f'print({json.dumps(message)!r}, flush=True)\n'
                'time.sleep(.03)\n'
                f'print({json.dumps(terminal)!r}, flush=True)\n'
                'sys.stderr.write("compiler probe")\nsys.exit(101)\n', encoding='utf-8')
            receipt, errors, artifacts = bench.build(sys.executable, root, None, root/'evidence', 1)
            self.assertEqual(receipt['exit'], 101)
            self.assertGreater(receipt['first_error_ns'], 0)
            self.assertLess(receipt['first_error_ns'], receipt['wall_ns'])
            self.assertEqual((errors, artifacts), ([message], []))
            self.assertEqual(receipt['terminals'], [False])
            self.assertEqual(receipt['last_reason'], 'build-finished')
            lines = (root/'evidence/cargo.jsonl').read_bytes().splitlines()
            self.assertEqual(list(map(json.loads, lines)), [message, terminal])
            self.assertEqual((root/'evidence/cargo.stderr').read_bytes(), b'compiler probe')

    def test_tools_for_reports_missing_toolchain_and_checks_cargo_home(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            fake_cargo = root / ('cargo.cmd' if os.name == 'nt' else 'cargo')
            fake_cargo.write_text('#!/bin/sh\nexit 0\n', encoding='utf-8')
            fake_cargo.chmod(0o700)
            with patch.dict(os.environ, {'PATH': str(root)}, clear=True):
                with self.assertRaisesRegex(ValueError, r'cargo is required.*CARGO_HOME/bin.*RUSTUP_HOME'):
                    bench.tools_for('macos', {'PATH': str(root / 'empty')})
                # An explicit empty env must not leak os.environ['PATH'].
                with self.assertRaisesRegex(ValueError, r'cargo is required'):
                    bench.tools_for('macos', {})

    def benchmark_fixture(self, root):
        repo = root/'repo'
        for name in (*bench.FILES, 'src/nested/extra.rs'):
            (repo/name).parent.mkdir(parents=True, exist_ok=True)
            body = bench.GOOD if name == bench.MAIN.as_posix() else b'// fixture'
            (repo/name).write_bytes(body + b'\n')
        # Unrelated repository files must never be part of the LF check.
        (repo/'CONTRIBUTING.md').write_bytes(b'local notes\r\n')
        return Namespace(mode='auto', pairs=1, jobs=1, repo=repo,
                         output=root/'out', mac_host_pin=None)

    def test_toolchain_checked_in_build_directory_before_timing(self):
        for mismatch in (None, 'cargo', 'rustc'):
            with self.subTest(mismatch=mismatch), tempfile.TemporaryDirectory() as temp:
                args = self.benchmark_fixture(Path(temp))
                probes = []

                def version(command, *, cwd, env, **kwargs):
                    name = Path(command[0]).name
                    self.assertEqual(command[1], {'cargo': '-Vv', 'rustc': '-vV'}[name])
                    # Even a difference below the version header should invalidate the run.
                    revision = 'original'
                    if cwd is not None:
                        self.assertEqual(cwd, Path(env['CARGO_HOME']).parent / bench.CONSUMER)
                        self.assertTrue((cwd/'src/main.rs').is_file())
                        self.assertEqual(Path(env['RUSTC']).name, 'rustc')
                        probes.append(name)
                        if name == mismatch:
                            revision = 'different'
                    return Namespace(stdout=f'{name} 1.0\nhost: x86_64-unknown-linux-gnu\ncommit: {revision}\n')

                with patch.dict(os.environ, {'RUSTUP_TOOLCHAIN': 'stable'}, clear=True), \
                        patch.object(bench.platform, 'system', return_value='Linux'), \
                        patch.object(bench.platform, 'machine', return_value='x86_64'), \
                        patch.object(bench, 'host_info', return_value={'mode': 'linux'}), \
                        patch.object(bench.shutil, 'which', side_effect=lambda name, **kw: str(Path(temp)/name)), \
                        patch.object(bench.subprocess, 'run', side_effect=version), \
                        patch.object(bench, 'cycle', return_value=dict(eligible=True, verified_repair=True)) as cycle:
                    if mismatch:
                        with self.assertRaisesRegex(ValueError, f'{mismatch} version.*RUSTUP_TOOLCHAIN'):
                            bench.run(args)
                        cycle.assert_not_called()
                    else:
                        self.assertTrue(bench.run(args))
                        self.assertEqual(cycle.call_count, 2)
                        self.assertEqual(probes, ['cargo', 'rustc'])
                summary = json.loads((args.output/'summary.json').read_text(encoding='utf-8'))
                self.assertEqual(summary['rustup_toolchain'], 'stable')
                self.assertEqual(summary['completed_cycles'], 0 if mismatch else 2)
                self.assertIn('src/nested/extra.rs', summary['source_sha256'])
                self.assertNotIn('CONTRIBUTING.md', summary['source_sha256'])

    def test_crlf_benchmark_inputs_refused_before_build(self):
        for name in (bench.MAIN.as_posix(), 'src/nested/extra.rs'):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temp:
                args = self.benchmark_fixture(Path(temp))
                path = args.repo/name
                path.write_bytes(path.read_bytes() + b'// extra\r\n')
                with patch.object(bench.platform, 'system', return_value='Linux'), \
                        patch.object(bench, 'host_info', return_value={'mode': 'linux'}), \
                        patch.object(bench, 'tools_for') as tools:
                    with self.assertRaisesRegex(ValueError, f'CRLF line endings in {name}'):
                        bench.run(args)
                    tools.assert_not_called()
                    self.assertFalse(args.output.exists())

    def test_malformed_cargo_records_deep_json_and_build_exception_cleanup(self):
        target = Path('scratch/dev/path-consumer/src/main.rs').resolve()
        self.assertEqual(bench.named_artifacts([None, {}, {'target': None}, {'target': {'name': 'x'}, 'manifest_path': 'a\0b'}], 'x', target), [])
        for bad in (
            [None],
            [{}],
            [{'target': {'name': 'strfence-path-consumer', 'src_path': str(target)}, 'message': {'code': 'E0599', 'spans': []}}],
            [{'target': {'name': 'strfence-path-consumer', 'src_path': str(target) + '\0'}, 'message': {'spans': [], 'children': []}}],
            [{'target': {'name': 'strfence-path-consumer', 'src_path': str(target)},
              'message': {'code': {'code': 'E0599'},
                          'spans': [{'is_primary': 1, 'file_name': 'src/main.rs', 'byte_start': 1, 'byte_end': 5}],
                          'children': []}}],
        ):
            with self.subTest(bad=bad):
                self.assertEqual(bench.reported_fault(bad, (1, 5), target), (False, False))

        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            # Deeply nested JSON is counted as malformed instead of crashing with RecursionError.
            depth = sys.getrecursionlimit() + 50
            deep = b'[' * depth + b'0' + b']' * depth + b'\n'
            process = MagicMock()
            process.stdout = io.BytesIO(deep)
            process.wait.return_value = 101
            with patch.object(bench.subprocess, 'Popen') as spawn:
                spawn.return_value.__enter__.return_value = process
                receipt, errors, artifacts = bench.build('cargo', root, None, root / 'deep', 1)
            self.assertEqual((receipt['malformed_records'], errors, artifacts), (1, [], []))

            # An exception mid-stream kills the child Cargo process before leaving Popen.
            def failing_stream():
                yield b'{"reason":"compiler-artifact"}\n'
                raise RuntimeError('stream interrupted')

            process = MagicMock()
            process.stdout = failing_stream()
            with patch.object(bench.subprocess, 'Popen') as spawn:
                spawn.return_value.__enter__.return_value = process
                with self.assertRaisesRegex(RuntimeError, 'stream interrupted'):
                    bench.build('cargo', root, None, root / 'interrupted', 1)
            process.kill.assert_called_once()

            # Invalid --repo fails before creating --output, and non-regular pin files are refused.
            pin_dir = root / 'pin-dir'
            pin_dir.mkdir()
            with self.assertRaisesRegex(ValueError, 'regular file'):
                bench.check_mac_pin('macos', pin_dir)
            out = root / 'no-output-on-bad-repo'
            args = Namespace(mode='auto', pairs=1, jobs=1, repo=root / 'missing-repo',
                             output=out, mac_host_pin=None)
            with patch.object(bench.platform, 'system', return_value='Darwin'), \
                    patch.object(bench, 'host_info', return_value={'mode': 'macos', 'sysctl.proc_translated': 0}):
                with self.assertRaises(FileNotFoundError):
                    bench.run(args)
            self.assertFalse(out.exists())
