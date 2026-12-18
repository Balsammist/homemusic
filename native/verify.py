"""Isolated unit/desktop entry point. Legacy GUI modules are never imported."""
import argparse
import datetime
import json
import os
import signal
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent


def main():
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument('--suite', choices=['unit', 'desktop', 'all'], default='unit')
    parser.add_argument('--output-dir', type=Path, required=True)
    parser.add_argument('--timeout', type=int, default=300)
    args = parser.parse_args()
    output = args.output_dir.resolve()
    if not output.is_relative_to(Path('/d')):
        parser.error('Evidence must be stored under /d')
    output.mkdir(parents=True, exist_ok=False)
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1',
               CARGO_HOME=str(ROOT/'cache/cargo'), CARGO_TARGET_DIR=str(ROOT/'native/target'),
               CARGO_BUILD_JOBS='2', TMPDIR=str(ROOT/'tmp'),
               HTTP_PROXY='http://127.0.0.1:2080', HTTPS_PROXY='http://127.0.0.1:2080',
               ALL_PROXY='http://127.0.0.1:2080', NO_PROXY='localhost,127.0.0.1,::1')
    for key in list(env):
        if key.startswith('HOMEMUSIC_TEST'):
            env.pop(key)
    env['PYTHONPATH'] = str(ROOT/'upstream/hub')
    cases = [
        ('rust', ['cargo', 'test', '--offline', '--locked', '--manifest-path', str(ROOT/'native/Cargo.toml')]),
        ('spotify_parser', [str(ROOT/'upstream/hub/.venv/bin/python'), '-B', '-m', 'unittest', 'discover', '-s', str(ROOT/'native/tests'), '-p', 'test_spotify_export.py']),
        ('favorite_intent', [str(ROOT/'upstream/hub/.venv/bin/python'), '-B', '-m', 'unittest', 'discover', '-s', str(ROOT/'native/tests'), '-p', 'test_import_favorite_intent.py']),
    ]
    if args.suite == 'desktop':
        cases = []
    if args.suite in ('desktop', 'all'):
        cases.extend([
            ('desktop_build', ['cargo', 'build', '--offline', '--locked', '--manifest-path', str(ROOT/'native/Cargo.toml')]),
            ('desktop', [sys.executable, '-B', str(ROOT/'native/verify_desktop.py'), '--output-dir', str(output/'desktop')]),
        ])
    results = []
    for name, command in cases:
        if name == 'desktop' and any(row['name'] == 'desktop_build' and row['status'] != 'passed' for row in results):
            results.append(dict(name=name, status='skipped', reason='desktop_build failed; stale binary will not be run'))
            continue
        log = output / (name+'.log')
        try:
            with log.open('w') as stream:
                result = subprocess.Popen(command, cwd=ROOT, env=env, stdout=stream,
                                          stderr=subprocess.STDOUT, start_new_session=True)
                try:
                    result.wait(timeout=args.timeout)
                finally:
                    # Reap remaining owned descendants even if the case exited first.
                    try:
                        os.killpg(result.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    result.wait()
            status = 'passed' if result.returncode == 0 else 'failed'
            reason = f'exit {result.returncode}'
        except (OSError, subprocess.TimeoutExpired) as error:
            status, reason = 'failed', type(error).__name__
        results.append(dict(name=name, status=status, reason=reason, log=str(log)))
    if args.suite == 'unit':
        results.append(dict(name='desktop', status='skipped', reason='Select --suite desktop or all for owned fixture checks'))
    report = output/'summary.json'
    report.write_text(json.dumps(dict(suite=args.suite, results=results), indent=2)+'\n')
    with Path('/d/codex/CHANGELOG.md').open('a') as audit:
        for path in [output, *output.rglob("*")]:
            audit.write(f'{datetime.datetime.now().isoformat(timespec="seconds")} CREATE {path} — isolated verification evidence.\n')
        audit.write(f'{datetime.datetime.now().isoformat(timespec="seconds")} MODIFY {ROOT}/native/target, {ROOT}/cache/cargo — offline Rust test build artifacts.\n')
    print(report.read_text())
    return int(any(row['status'] == 'failed' for row in results))


if __name__ == '__main__':
    sys.exit(main())
