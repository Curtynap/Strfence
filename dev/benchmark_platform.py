"""Measure a scratch-only failure and repair in the real Strfence path consumer.

Examples from the Strfence checkout:
  python3 dev/benchmark_platform.py --mode macos --jobs 6 --output mac-6
  python3 dev/benchmark_platform.py --mode linux --jobs 6 --output ubuntu-6
  python dev/benchmark_platform.py --mode windows --jobs 6 --output windows-6

--jobs bounds Cargo workers. macOS chooses core placement. Compare Linux
results within the recorded distro, version, architecture and runtime context.
The cold/warm distinction applies to Cargo build artifacts, not the OS cache.
"""
import argparse
import ctypes
import errno
import hashlib
import json
import os
from pathlib import Path, PureWindowsPath
import platform
import plistlib
import shlex
import shutil
import subprocess
import sys
import sysconfig
import tempfile
import time
import uuid


CONSUMER = Path('dev/path-consumer')
MAIN = CONSUMER / 'src/main.rs'
FILES = ('Cargo.toml', 'src/lib.rs', 'README.md', 'dev/path-consumer/Cargo.toml',
         'dev/path-consumer/Cargo.lock', MAIN.as_posix())
GOOD, BAD = b'emit(label.text());', b'emit(label.tetx());'
MODES = {'Darwin': 'macos', 'Linux': 'linux', 'Windows': 'windows'}
VERSION_FLAGS = {'cargo': '-Vv', 'rustc': '-vV'}


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2, ensure_ascii=True) + '\n', encoding='utf-8')


def native_mode(requested, system):
    actual = MODES.get(system)
    if not actual or requested not in ('auto', actual):
        raise ValueError(f'requested {requested}, running on {system}')
    return actual


def mac_host_digest():
    result = subprocess.run(['/usr/sbin/ioreg', '-a', '-r', '-d', '1', '-c', 'IOPlatformExpertDevice'],
                            capture_output=True, timeout=5, check=True)
    devices = plistlib.loads(result.stdout)
    values = [d['IOPlatformUUID'] for d in devices if 'IOPlatformUUID' in d]
    if len(values) != 1:
        raise ValueError('cannot identify one macOS hardware UUID')
    try:
        identifier = uuid.UUID(values[0])
    except (TypeError, ValueError, AttributeError):
        raise ValueError('macOS reported an invalid hardware UUID') from None
    if identifier.int in (0, (1 << 128)-1):
        raise ValueError('macOS reported an unset hardware UUID')
    return hashlib.sha256(b'strfence/benchmark-platform/macos-host/v1\x00' + identifier.bytes).hexdigest()


def check_mac_pin(mode, path):
    if path is None:
        return None
    if mode != 'macos':
        raise ValueError('this enrollment requires the pinned macOS host')
    if not path.is_file():
        raise ValueError('macOS host pin must be a regular file')
    expected = path.read_text(encoding='ascii').strip()
    if len(expected) != 64 or any(c not in '0123456789abcdef' for c in expected):
        raise ValueError('invalid macOS host pin')
    actual = mac_host_digest()
    if expected != actual:
        raise ValueError('this macOS machine does not match the enrolled host pin')
    return actual


def mac_translation_status():
    # Query the current Python process. A separate sysctl program can run natively.
    value = ctypes.c_int()
    size = ctypes.c_size_t(ctypes.sizeof(value))
    query = ctypes.CDLL(None, use_errno=True).sysctlbyname
    query.argtypes = [ctypes.c_char_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_size_t),
                      ctypes.c_void_p, ctypes.c_size_t]
    query.restype = ctypes.c_int
    if query(b'sysctl.proc_translated', ctypes.byref(value), ctypes.byref(size), None, 0):
        if ctypes.get_errno() == errno.ENOENT:  # Apple's documented native result on older Intel Macs.
            return 0
        raise OSError('could not verify the macOS process translation status')
    if size.value != ctypes.sizeof(value):
        raise ValueError('incomplete macOS process translation status')
    return value.value


def require_native_process(host):
    if host['mode'] == 'macos' and host.get('sysctl.proc_translated') != 0:
        raise ValueError('native macOS process required; Rosetta or unknown translation status')
    if host['mode'] == 'windows':
        state = host['windows_machine']
        native = state.get('native')
        by_arch = {'amd64': 0x8664, 'x86_64': 0x8664, 'arm64': 0xaa64, 'aarch64': 0xaa64,
                   'x86': 0x014c, 'i386': 0x014c, 'i686': 0x014c}
        by_python = {'win-amd64': 0x8664, 'win-arm64': 0xaa64, 'win32': 0x014c}
        if (state.get('process') != 0 or not native or native != by_arch.get(host['arch'].lower())
                or native != by_python.get(host['python_platform'].lower())):
            raise ValueError('native Windows process required; IsWow64Process2, Python and the reported host architecture must agree')


def host_info(mode):
    host = dict(mode=mode, arch=platform.machine(), kernel=platform.release(), cpus=os.cpu_count(),
                python=platform.python_version())
    if mode == 'linux':
        info = {}
        for path in (Path('/etc/os-release'), Path('/usr/lib/os-release')):
            if path.is_file():
                for line in path.read_text(encoding='utf-8').splitlines():
                    key, _, value = line.partition('=')
                    if key in ('ID', 'VERSION_ID', 'PRETTY_NAME', 'VERSION_CODENAME'):
                        try:
                            words = shlex.split(value)
                        except ValueError:
                            info[key] = value
                        else:
                            info[key] = words[0] if len(words) == 1 else value
                break
        libc, version = platform.libc_ver()
        try:
            libc, version = os.confstr('CS_GNU_LIBC_VERSION').split()
        except (AttributeError, OSError, TypeError, ValueError):
            # musl's loader identifies itself on stderr, including its version.
            loaders = sorted(Path('/lib').glob('ld-musl-*.so.1'))
            if not libc and len(loaders) == 1:
                result = subprocess.run([loaders[0], '--version'], capture_output=True, timeout=5)
                lines = (result.stderr + result.stdout).decode(errors='replace').splitlines()
                if lines and lines[0].startswith('musl libc'):
                    libc = 'musl'
                    version = next((line[8:] for line in lines if line.startswith('Version ')), None)
        markers = [p for p in ('/.dockerenv', '/run/.containerenv') if Path(p).exists()]
        virt = {}
        tool = shutil.which('systemd-detect-virt')
        if tool:
            for kind in ('container', 'vm'):
                result = subprocess.run([tool, '--' + kind], capture_output=True, timeout=5)
                if result.returncode in (0, 1):
                    virt[kind] = result.stdout.decode(errors='replace').strip() or None
        host.update(os_release=info, libc={'name': libc or None, 'version': version or None},
                    allowed_cpus=sorted(os.sched_getaffinity(0)), container_markers=markers, detected_virtualization=virt)
    elif mode == 'macos':
        host['os_version'] = platform.mac_ver()[0]
        host['sysctl.proc_translated'] = mac_translation_status()
        for key in ('hw.model', 'hw.physicalcpu', 'hw.logicalcpu'):
            result = subprocess.run(['/usr/sbin/sysctl', '-n', key], capture_output=True, timeout=5)
            host[key] = result.stdout.decode().strip() if result.returncode == 0 else None
    else:
        host['os_version'] = platform.win32_ver()
        host['python_platform'] = sysconfig.get_platform()
        # An emulated x64 interpreter can report AMD64 on native ARM64 Windows.
        try:
            kernel = ctypes.WinDLL('kernel32', use_last_error=True)
            kernel.GetCurrentProcess.argtypes = []
            kernel.GetCurrentProcess.restype = ctypes.c_void_p
            kernel.IsWow64Process2.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ushort),
                                              ctypes.POINTER(ctypes.c_ushort)]
            kernel.IsWow64Process2.restype = ctypes.c_int32
            process, native = ctypes.c_ushort(), ctypes.c_ushort()
            if not kernel.IsWow64Process2(kernel.GetCurrentProcess(), ctypes.byref(process), ctypes.byref(native)):
                raise ctypes.WinError(ctypes.get_last_error())
            host['windows_machine'] = dict(process=process.value, native=native.value, emulated=bool(process.value))
        except (AttributeError, OSError) as exc:
            host['windows_machine'] = {'unavailable':str(exc)}
    return host


def tool_version(name, path, env, cwd=None):
    return subprocess.run([path, VERSION_FLAGS[name]], cwd=cwd, env=env,
                          capture_output=True, encoding='utf-8', timeout=10, check=True).stdout


def tools_for(mode, env):
    tools = {}
    cargo_home = os.environ.get('CARGO_HOME')
    cargo_bin = str(Path(cargo_home) / 'bin') if cargo_home else None
    path_var = env.get('PATH', '') if env is not None else None
    for name in VERSION_FLAGS:
        override = os.environ.get(name.upper())
        if override:
            path = shutil.which(override, path=path_var)
        else:
            path = shutil.which(name, path=path_var) or (
                shutil.which(name, path=cargo_bin) if cargo_bin else None
            )
        if not path:
            checked = f'{name.upper()}={override!r}, PATH, and CARGO_HOME/bin' if override else f'{name.upper()}, PATH, and CARGO_HOME/bin'
            raise ValueError(
                f'{name} is required (checked {checked}; '
                'install Rust or set PATH, CARGO/RUSTC, CARGO_HOME, and RUSTUP_HOME)'
            )
        probe_env = dict(env) if env is not None else dict(os.environ)
        bin_dir = str(Path(path).resolve().parent)
        current_path = probe_env.get('PATH', '')
        if bin_dir not in current_path.split(os.pathsep):
            probe_env['PATH'] = bin_dir + (os.pathsep + current_path if current_path else '')
        version = tool_version(name, path, probe_env)
        host = next((line[6:] for line in version.splitlines() if line.startswith('host: ')), None)
        tools[name] = dict(path=os.path.abspath(path), verbose_version=version, host=host)
    triple = tools['rustc']['host']
    if not triple or triple != tools['cargo']['host'] or {'linux':'-linux-', 'macos':'-apple-darwin', 'windows':'-windows-'}[mode] not in triple:
        raise ValueError('Cargo/rustc host triples do not match this operating system')
    arch = platform.machine().lower()
    aliases = {'arm64':'aarch64', 'amd64':'x86_64', 'i386':'i686', 'i486':'i686', 'i586':'i686'}
    if aliases.get(arch, arch) != triple.split('-', 1)[0]:
        raise ValueError(f'compiler host {triple} does not match the Python host architecture {arch}')
    return tools


def check_build_tools(tools, cwd, env):
    # rustup proxies can select a different toolchain in the scratch directory.
    for name, tool in tools.items():
        seen = tool_version(name, tool['path'], env, cwd)
        if seen != tool['verbose_version']:
            raise ValueError(f'{name} version in the build directory differs from the recorded version. '
                             'Set RUSTUP_TOOLCHAIN or explicit CARGO and RUSTC paths for both steps.')


def build(cargo, cwd, env, out, jobs):
    out.mkdir()
    command = [cargo, 'build', '--locked', '--offline', '--jobs', str(jobs), '--message-format=json']
    errors, artifacts, terminals = [], [], []
    first_error_ns = None
    parse_errors = 0
    last_reason = None
    with (out/'cargo.jsonl').open('xb') as stdout, (out/'cargo.stderr').open('xb') as stderr:
        start = time.monotonic_ns()
        with subprocess.Popen(command, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=stderr) as process:
            try:
                for raw in process.stdout:
                    seen = time.monotonic_ns()
                    stdout.write(raw)
                    try:
                        record = json.loads(raw)
                        kind = record['reason']
                        last_reason = kind
                        if kind == 'compiler-message' and record['message']['level'] == 'error':
                            if first_error_ns is None:
                                first_error_ns = seen - start
                            errors.append(record)
                        elif kind == 'compiler-artifact':
                            artifacts.append(record)
                        elif kind == 'build-finished':
                            terminals.append(record['success'])
                    except (ValueError, KeyError, TypeError, RecursionError):
                        parse_errors += 1
                exit_code = process.wait()
            except BaseException:
                process.kill()
                raise
        end = time.monotonic_ns()
    receipt = dict(command=command, cwd=str(cwd), exit=exit_code, launch_ns=start, exit_ns=end, wall_ns=end-start, first_error_ns=first_error_ns,
                   compiler_errors=len(errors), malformed_records=parse_errors, terminals=terminals, last_reason=last_reason)
    save(out/'process.json', receipt)
    return receipt, errors, artifacts


def named_artifacts(rows, name, manifest):
    matched = []
    for r in rows:
        if not isinstance(r, dict):
            continue
        target = r.get('target')
        manifest_path = r.get('manifest_path')
        if (isinstance(target, dict) and target.get('name') == name
                and isinstance(manifest_path, str) and '\0' not in manifest_path
                and Path(manifest_path).resolve() == manifest):
            matched.append(r)
    return matched


def reported_fault(errors, span, main_file):
    if len(errors) != 1 or not isinstance(errors[0], dict):
        return False, False
    message = errors[0].get('message')
    target = errors[0].get('target')
    if not isinstance(message, dict) or not isinstance(target, dict):
        return False, False
    spans = message.get('spans')
    children = message.get('children', ())
    code = message.get('code')
    src_path = target.get('src_path')
    if (not isinstance(spans, list) or not isinstance(children, list)
            or not isinstance(src_path, str) or '\0' in src_path):
        return False, False
    def matches(s):
        return (isinstance(s, dict) and isinstance(s.get('file_name'), str)
                and PureWindowsPath(s['file_name']).as_posix() == 'src/main.rs'
                and (s.get('byte_start'), s.get('byte_end')) == span)
    primary = [s for s in spans if isinstance(s, dict) and s.get('is_primary') is True]
    match = (target.get('name') == 'strfence-path-consumer' and Path(src_path).resolve() == main_file
             and isinstance(code, dict) and code.get('code') == 'E0599'
             and len(primary) == 1 and matches(primary[0]))
    suggested = any(
        matches(s) and s.get('suggested_replacement') == 'text'
        for part in [message, *children]
        if isinstance(part, dict) and isinstance(part.get('spans'), list)
        for s in part['spans']
    )
    return match, suggested


def cycle(scratch, source, cargo, env, out, jobs, warm):
    out.mkdir()
    file = scratch/MAIN
    cwd = scratch/CONSUMER
    bad = source.replace(GOOD, BAD)
    offset = bad.index(BAD) + BAD.index(b'tetx')
    file.write_bytes(bad)
    raw, errors, artifacts = build(cargo, cwd, env, out/'failure', jobs)
    match, suggested = reported_fault(errors, (offset, offset+4), file)
    library = named_artifacts(artifacts, 'strfence', scratch/'Cargo.toml')
    observed_fresh = library[0]['fresh'] if len(library) == 1 else None
    eligible = (raw['exit'] == 101 and raw['terminals'] == [False] and raw['malformed_records'] == 0
                and raw['last_reason'] == 'build-finished' and match and observed_fresh is warm)
    record = dict(cache='warm' if warm else 'cold', library_fresh=observed_fresh, first_error_ns=raw['first_error_ns'],
                  failure_wall_ns=raw['wall_ns'], exact_diagnostic=match, compiler_suggested=suggested,
                  eligible=eligible, verified_repair=False, verified_workflow_wall_ns=None, edit={'file':'src/main.rs', 'byte_start':offset,
                  'byte_end':offset+4, 'old':'tetx','new':'text'})
    if eligible:
        repaired = bad[:offset] + b'text' + bad[offset+4:]
        if repaired != source:
            raise ValueError('repair did not restore the original consumer bytes')
        file.write_bytes(repaired)
        fixed, errors, artifacts = build(cargo, cwd, env, out/'repair', jobs)
        record['repair_build_wall_ns'] = fixed['wall_ns']
        products = named_artifacts(artifacts, 'strfence-path-consumer', cwd/'Cargo.toml')
        if fixed['exit'] == 0 and fixed['terminals'] == [True] and fixed['malformed_records'] == 0 and fixed['last_reason'] == 'build-finished' and not errors and len(products) == 1:
            exe = Path(products[0]['executable']).resolve()
            expected = Path(env['CARGO_TARGET_DIR'])/'debug'/('strfence-path-consumer' + ('.exe' if os.name == 'nt' else ''))
            if exe == expected and exe.is_file():
                t = time.monotonic_ns()
                result = subprocess.run([exe], cwd=cwd, env=env, capture_output=True, timeout=10)
                done = time.monotonic_ns()
                record['run_wall_ns'] = done-t
                (out/'program.stdout').write_bytes(result.stdout)
                (out/'program.stderr').write_bytes(result.stderr)
                saved = out/exe.name
                shutil.copy2(exe, saved)
                record['executable'] = saved.name
                record['executable_sha256'] = hashlib.sha256(saved.read_bytes()).hexdigest()
                record['program_exit'] = result.returncode
                record['verified_repair'] = result.returncode == 0 and result.stdout in (b'product\n', b'product\r\n') and not result.stderr
                if record['verified_repair']:
                    record['verified_workflow_wall_ns'] = done-raw['launch_ns']
    save(out/'result.json', record)
    return record


def run(args):
    mode = native_mode(args.mode, platform.system())
    if args.jobs < 1 or args.pairs < 1:
        raise ValueError('--jobs and --pairs must be positive')
    host = host_info(mode)
    require_native_process(host)
    mac_pin = check_mac_pin(mode, args.mac_host_pin)
    repo = args.repo.resolve()
    source = {name: (repo/name).read_bytes() for name in FILES}
    for src_path in sorted(p for p in (repo / 'src').rglob('*.rs') if p.is_file()):
        rel = src_path.relative_to(repo).as_posix()
        if rel not in source:
            source[rel] = src_path.read_bytes()
    # The scratch build and its source hashes must use identical inputs across hosts.
    crlf = [name for name, data in source.items() if b'\r\n' in data]
    if crlf:
        raise ValueError(f'CRLF line endings in {", ".join(crlf)}. '
                         'Use LF benchmark inputs. See the Windows instructions in dev/README.md.')
    main = source[MAIN.as_posix()]
    if main.count(GOOD) != 1 or BAD in main:
        raise ValueError('expected one original path-consumer call for the scratch edit')
    root = args.output.absolute()
    root.mkdir(parents=True, exist_ok=False)
    inputs = root/'inputs'
    for name, data in source.items():
        (inputs/name).parent.mkdir(parents=True, exist_ok=True)
        (inputs/name).write_bytes(data)
    summary = dict(schema=1, host=host, enrolled_mac_host_digest=mac_pin, jobs=args.jobs, planned_cycles=2*args.pairs, completed_cycles=0,
                   eligible_cycles=0, verified_repairs=0, repo=str(repo), source_sha256={n:hashlib.sha256(b).hexdigest() for n,b in source.items()},
                   workload='Injected typo in the real path-consumer; known edit verified by build and program output.',
                   first_error_clock='Parent Cargo launch to receipt of the first complete compiler error JSON line.', results=[])
    save(root/'summary.json', summary)
    env = {k:v for k,v in os.environ.items() if not k.startswith('CARGO_') and k not in ('RUSTC','RUSTFLAGS','RUSTC_WRAPPER','RUSTC_WORKSPACE_WRAPPER')}
    env['RUSTUP_AUTO_INSTALL'] = '0'
    summary['rustup_toolchain'] = env.get('RUSTUP_TOOLCHAIN')
    try:
        tools = tools_for(mode, env)
        summary['tools'] = tools
        save(root/'summary.json', summary)
        for i in range(1, args.pairs+1):
            with tempfile.TemporaryDirectory(prefix='strfence-platform-') as tmp:
                scratch = Path(tmp).resolve()
                shutil.copytree(inputs, scratch, dirs_exist_ok=True)
                pair = root/f'pair-{i:03}'
                pair.mkdir()
                env.update(CARGO_HOME=str(scratch/'cargo-home'), CARGO_TARGET_DIR=str(scratch/'target'),
                           CARGO_BUILD_BUILD_DIR=str(scratch/'build'), RUSTC=tools['rustc']['path'])
                check_build_tools(tools, scratch/CONSUMER, env)
                for cache in ('cold', 'warm'):
                    result = cycle(scratch, main, tools['cargo']['path'], env, pair/cache, args.jobs, cache=='warm')
                    summary['results'].append(dict(pair=i, **result))
                    summary['completed_cycles'] += 1
                    summary['eligible_cycles'] += int(result['eligible'])
                    summary['verified_repairs'] += int(result['verified_repair'])
                    save(root/'summary.json', summary)
        return summary['planned_cycles'] == summary['verified_repairs']
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        summary['error'] = str(exc)
        save(root/'summary.json', summary)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--mode', choices=('auto', *MODES.values()), default='auto')
    parser.add_argument('--output', required=True, type=Path, help='new directory for raw streams and results')
    parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument('--mac-host-pin', type=Path, help='require this file’s OS-specific hardware digest before running Cargo')
    parser.add_argument('--jobs', type=int, default=1)
    parser.add_argument('--pairs', type=int, default=1, help='independent cold/warm pairs')
    args = parser.parse_args()
    try:
        passed = run(args)
        print(args.output.absolute()/'summary.json')
        return 0 if passed else 1
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print(f'Benchmark refused: {exc}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
