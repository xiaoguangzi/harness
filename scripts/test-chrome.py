#!/usr/bin/env python3
"""Run the Rust Chrome integration tests on macOS, never against a personal browser.

python3 -I scripts/test-chrome.py --app '/path/to/Google Chrome for Testing.app'
Add --manifest-path /path/to/snapshot/Cargo.toml to test an earlier checkout.
Requires cached Cargo dependencies and an installed full Chrome for Testing build.
"""

import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import plistlib
import subprocess
import tempfile
from threading import Thread
import time


HOST = 'com.harness_agent.chrome.json'


def activation_witness(work):
    # In headless Chrome even an *inactive* tab can report visibilityState == 'visible'.
    # This read-only event listener records actual activation, including a switch-and-restore.
    # No tab permissions, content scripts, DOM injection, actions or remote debugging port.
    journal = work / 'activations'

    class Events(BaseHTTPRequestHandler):
        def do_GET(self):
            event = self.path.removeprefix('/')
            if event == 'ready' or event.isdecimal():
                with journal.open('a') as f:
                    f.write(event + '\n')
                self.send_response(204)
            else:
                self.send_response(404)
            self.end_headers()

        def log_message(self, *args):
            pass

    server = HTTPServer(('127.0.0.1', 0), Events)
    Thread(target=server.serve_forever, daemon=True).start()
    base = f'http://127.0.0.1:{server.server_port}/'
    witness = work / 'activation-witness'
    witness.mkdir()
    (witness / 'manifest.json').write_text(json.dumps({
        'manifest_version': 3, 'name': 'Local test tab-activation witness', 'version': '1.0',
        'host_permissions': ['http://127.0.0.1/*'], 'background': {'service_worker': 'witness.js'},
    }))
    (witness / 'witness.js').write_text(
        f"const record = event => fetch('{base}' + event);\n"
        "chrome.tabs.onActivated.addListener(({tabId}) => record(tabId));\n"
        "record('ready');\n")
    return witness, journal, server


def test_binary(manifest, target):
    common = ['--manifest-path', str(manifest), '--locked', '--offline', '--target-dir', str(target)]
    # Only the build inherits the developer's environment (Cargo's existing cache).
    subprocess.run(['cargo', 'build', '--bin', 'harness', *common], check=True)
    build = subprocess.run(['cargo', 'test', '--bin', 'harness', '--no-run',
                            '--message-format=json-render-diagnostics', *common],
                           stdout=subprocess.PIPE, text=True, check=True)
    for line in build.stdout.splitlines():
        record = json.loads(line)
        if record.get('executable') and record['profile']['test'] and record['target']['name'] == 'harness':
            return Path(record['executable'])
    raise RuntimeError('Cargo did not report the harness test binary')


def run_tests(work, chrome, host, tests, case_filter=''):
    home, tmp = work / 'home', work / 'tmp'
    # Use the *same* disposable directory for --user-data-dir and the installer's
    # NativeMessagingHosts registration; the manifest points at the binary we built.
    profile = home / 'Library/Application Support/Google/Chrome'
    profile.mkdir(parents=True)
    tmp.mkdir()
    env = {'PATH': '/usr/bin:/bin', 'HOME': str(home), 'CFFIXED_USER_HOME': str(home),
           'TMPDIR': str(tmp), 'HARNESS_CHROME_TEST_HOME': str(home)}
    subprocess.run([host, 'chrome', 'install'], cwd=work, env=env, check=True)
    registration = json.loads((profile / 'NativeMessagingHosts' / HOST).read_text())
    if Path(registration['path']).resolve() != host.resolve():
        raise RuntimeError('installer did not register the test binary')
    extension = home / 'harness-extension'
    witness, journal, server = activation_witness(work)
    env['HARNESS_CHROME_ACTIVATIONS'] = str(journal)
    extensions = f'{extension},{witness}'
    args = [chrome, '--headless=new', f'--user-data-dir={profile}', f'--load-extension={extensions}',
            f'--disable-extensions-except={extensions}', '--no-first-run', '--no-default-browser-check',
            '--disable-background-networking', '--disable-component-update', '--disable-sync',
            '--use-mock-keychain', '--window-size=1280,900', '--enable-logging=stderr',
            '--proxy-server=http://127.0.0.1:9', '--proxy-bypass-list=127.0.0.1;localhost;[::1]',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost', 'about:blank']
    log = work / 'browser.log'
    with log.open('wb') as stderr:
        browser = subprocess.Popen(args, cwd=work, env=env, stdout=stderr, stderr=stderr)
    try:
        run = home / '.harness/chrome/run'
        deadline = time.monotonic() + 20
        status = 'No socket found in temporary HOME.'
        while True:
            if browser.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError(f'No authenticated native host in temporary HOME. Last status:\n{status}\n'
                                   f'Chrome log:\n{log.read_text(errors="replace")[-4000:]}')
            if list(run.glob('*.sock')):
                status = subprocess.check_output([host, 'chrome', 'status'], cwd=work, env=env, text=True, timeout=10)
                # Both wire-protocol versions must complete the handshake, not just open a socket.
                if any(line.startswith('browser: ') and (line.endswith(' is connected') or
                       line.startswith('browser: connected to ')) for line in status.splitlines()):
                    break
            time.sleep(0.1)
        print(status, flush=True)
        listing = subprocess.check_output([tests, 'chrome::live_test::', '--ignored', '--list'],
                                          cwd=work, env=env, text=True)
        cases = [line.rsplit(': ', 1)[0] for line in listing.splitlines() if line.endswith(': test') and case_filter in line]
        if not cases:
            raise RuntimeError(f'no ignored Chrome live tests matched {case_filter!r}')
        # A fresh process per case: the shared bridge has a reader task bound to that
        # test's Tokio runtime. Do not hide independent failures behind the first one.
        failed = []
        for case in sorted(cases, key=lambda name: ('unanswered_dialog' in name, name)):
            try:
                subprocess.run([tests, case, '--exact', '--ignored', '--nocapture'], cwd=work,
                               env=env, check=True, timeout=150)
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                failed.append(case)
        if failed:
            raise RuntimeError(f'{len(failed)}/{len(cases)} live cases failed: ' + ', '.join(failed))
        print(f'{len(cases)}/{len(cases)} live cases passed', flush=True)
    finally:
        # Signal only the child we started. Chrome closes its own helpers and native port.
        browser.terminate()
        try:
            browser.wait(timeout=8)
        except subprocess.TimeoutExpired:
            browser.kill()
            browser.wait()
        server.shutdown()
        server.server_close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', required=True, type=Path, help='installed Google Chrome for Testing.app (macOS)')
    parser.add_argument('--manifest-path', type=Path, default=Path(__file__).resolve().parents[1] / 'Cargo.toml')
    parser.add_argument('--case', default='', help='only run live cases whose name contains this text')
    args = parser.parse_args()
    app = args.app.expanduser().resolve(strict=True)
    with (app / 'Contents/Info.plist').open('rb') as f:
        info = plistlib.load(f)
    if info['CFBundleIdentifier'] != 'com.google.chrome.for.testing':
        parser.error('--app must be the full Google Chrome for Testing.app, not a personal Chrome installation')
    chrome = app / 'Contents/MacOS' / info['CFBundleExecutable']
    print(f'Chrome for Testing {info["CFBundleShortVersionString"]}', flush=True)
    # Keep the socket path short (sockaddr_un on macOS); no artifacts escape this prefix.
    with tempfile.TemporaryDirectory(prefix='harness-e2e.', dir='/tmp') as directory:
        work = Path(directory)
        target = work / 'target'
        tests = test_binary(args.manifest_path.resolve(strict=True), target)
        run_tests(work, chrome, target / 'debug/harness', tests, args.case)


if __name__ == '__main__':
    main()
