#!/usr/bin/env python3
"""Black-box MVP contracts against a compiled CLI and real Linux Mihomo.
Python is test tooling only. Production is also exercised with PATH empty.
CLASH_RUST_BINARY=/absolute/clash MIHOMO_BINARY=/absolute/mihomo python3 tests/integration.py
"""
import base64
import errno
import hashlib
import fcntl
import http.server
import io
import json
import os
import platform
from pathlib import Path
import pty
import select
import signal
import socket
import ssl
import subprocess
import sys
import tarfile
import tempfile
import termios
import threading
import time
import unittest
import urllib.request
import urllib.parse

BINARY = Path(os.environ.get('CLASH_RUST_BINARY', 'target/debug/clash')).resolve()
CORE = Path(os.environ['MIHOMO_BINARY']).resolve() if os.environ.get('MIHOMO_BINARY') else None
PROXY_KEYS = ('http_proxy', 'https_proxy', 'HTTP_PROXY', 'HTTPS_PROXY', 'all_proxy', 'ALL_PROXY')


def free_ports():
    sockets = [socket.socket() for _ in range(3)]
    try:
        for sock in sockets:
            sock.bind(('127.0.0.1', 0))
        return [sock.getsockname()[1] for sock in sockets]
    finally:
        for sock in sockets:
            sock.close()


class Fixture(http.server.BaseHTTPRequestHandler):
    sources = {}
    slow_started = threading.Event()

    def body_for(self, target):
        # HTTP proxies receive absolute-form targets; tunneled traffic uses paths.
        parsed = urllib.parse.urlsplit(target)
        path = parsed.path + ('?' + parsed.query if parsed.query else '')
        return self.sources.get(path, b'UPSTREAM_OK')

    def do_GET(self):
        if self.path == '/slow':
            self.send_response(200)
            self.send_header('Content-Length', '100')
            self.end_headers()
            self.wfile.write(b'x')
            self.wfile.flush()
            self.slow_started.set()
            time.sleep(1.5)
            try:
                self.wfile.write(b'x' * 99)
            except (BrokenPipeError, ConnectionResetError):
                pass
            return
        body = self.body_for(self.path)
        if self.path == '/negotiated' and not self.headers.get('User-Agent', '').startswith('clash.meta/'):
            body = b'<html>select a client</html>'
        self.send_response(200)
        self.send_header('Content-Type', 'text/html; charset=UTF-8')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_CONNECT(self):
        self.send_response(200)
        self.end_headers()
        self.connection.settimeout(3)
        try:
            request = self.rfile.readline(8192)
            if not request.startswith(b'GET '):
                return
            while self.rfile.readline(8192) not in (b'\r\n', b'\n', b''):
                pass
            path = request.split()[1].decode()
            body = self.body_for(path)
            self.wfile.write(('HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n' % len(body)).encode() + body)
            self.wfile.flush()
        except OSError:
            pass

    def log_message(self, *_):
        pass


class Harness:
    def __init__(self, directory):
        self.root = Path(directory)
        self.root.mkdir()
        (self.root / 'bin').mkdir()
        if CORE:
            (self.root / 'bin/mihomo').write_bytes(CORE.read_bytes())
            (self.root / 'bin/mihomo').chmod(0o755)
        self.env = {k: v for k, v in os.environ.items() if k not in PROXY_KEYS and not k.startswith('CLASH_OPERATION_LOCK_')}
        self.env.pop('MIHOMO_BINARY', None)
        ports = free_ports()
        self.env.update(CLASH_HTTP_PROXY=f'http://127.0.0.1:{ports[0]}',
                        CLASH_SOCKS_PROXY=f'socks5h://127.0.0.1:{ports[1]}',
                        MIHOMO_API_URL=f'http://127.0.0.1:{ports[2]}')
        self.command = [str(BINARY), '--root', str(self.root), 'worker']

    def worker(self, action, args=(), ok=True, env=None):
        result = subprocess.run(self.command, input=json.dumps({'action': action, 'args': list(args)}),
                                env=env or self.env, text=True, capture_output=True, timeout=50)
        payload = json.loads(result.stdout)
        if ok and (result.returncode or not payload.get('ok')):
            raise AssertionError(f'{action}: {payload}')
        if not ok and (not result.returncode or payload.get('ok')):
            raise AssertionError(f'{action} unexpectedly succeeded')
        return payload.get('result') if ok else payload

    def state(self):
        return json.loads((self.root / 'runtime/mvp/state.json').read_text())

    def api(self, path):
        request = urllib.request.Request(self.env['MIHOMO_API_URL'] + path,
                                        headers={'Authorization': 'Bearer ' + self.state()['secret']})
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=3) as response:
            return json.load(response)

    def traffic(self, url='http://fixture.invalid/proof'):
        request = urllib.request.Request(url)
        request.set_proxy(self.env['CLASH_HTTP_PROXY'].split('://')[1], 'http')
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=3) as response:
            return response.read()

    def cli(self, *args, **kwargs):
        return subprocess.run([str(BINARY), '--root', str(self.root), *args], env=kwargs.pop('env', self.env),
                              text=True, capture_output=True, timeout=50, **kwargs)


class WorkerContract(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='clash-rust-protocol-')
        self.addCleanup(self.temp.cleanup)
        self.h = Harness(Path(self.temp.name) / 'app')

    def subscription_server(self, body=b'', status=200):
        requests = []
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append(self.path)
                self.send_response(status)
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f'http://127.0.0.1:{server.server_port}', requests

    def test_subscription_download_reaches_direct_server_with_broken_proxy(self):
        url, requests = self.subscription_server()
        self.h.env.update({key: 'http://127.0.0.1:1' for key in PROXY_KEYS})
        self.h.env.update(no_proxy='', NO_PROXY='')
        self.h.worker('add', ['Direct', url + '/subscription'], ok=False)
        self.assertEqual(requests, ['/subscription'])

    def test_successful_direct_download_does_not_contact_shell_proxy(self):
        url, direct_requests = self.subscription_server(b'proxies: []')
        proxy, proxy_requests = self.subscription_server()
        self.h.env.update(http_proxy=proxy, HTTP_PROXY=proxy, no_proxy='', NO_PROXY='')
        # No core is installed: provider validation fails after a successful fetch.
        self.h.worker('add', ['Direct', url + '/subscription'], ok=False)
        self.assertEqual(direct_requests, ['/subscription'])
        self.assertEqual(proxy_requests, [])

    def test_subscription_download_falls_back_to_proxy_when_direct_fails(self):
        proxy, requests = self.subscription_server()
        self.h.env.update(http_proxy=proxy, HTTP_PROXY=proxy, no_proxy='', NO_PROXY='')
        self.h.worker('add', ['Fallback', 'http://127.0.0.1:1/subscription'], ok=False)
        self.assertEqual(requests, ['http://127.0.0.1:1/subscription'])

    def test_no_duplicate_requests_and_redacted_http_errors(self):
        proxy, hits = self.subscription_server()
        direct, requests = self.subscription_server(b'server-secret', 429)
        self.h.env.update(http_proxy=proxy, no_proxy='')
        payload = self.h.worker('add', ['Test', direct + '/sub?token=PRIVATE'], ok=False)
        self.assertEqual(requests, ['/sub?token=PRIVATE'])
        self.assertIn('429', payload['error'])
        self.assertNotIn('PRIVATE', str(payload))
        self.assertNotIn('server-secret', str(payload))
        self.assertEqual(hits, [])

    def test_no_proxy_and_missing_proxy_do_not_repeat_direct_errors(self):
        direct, requests = self.subscription_server(status=503)
        for env in [{}, dict(http_proxy='http://127.0.0.1:1', no_proxy='127.0.0.1')]:
            payload = self.h.worker('add', ['Test', direct], ok=False, env=dict(self.h.env, **env))
            self.assertIn('503', payload['error'])
        self.assertEqual(requests, ['/', '/'])

    def test_both_download_errors_are_visible_without_tokens(self):
        direct, _ = self.subscription_server(status=502)
        proxy, _ = self.subscription_server(status=403)
        self.h.env.update(http_proxy=proxy, no_proxy='')
        payload = self.h.worker('add', ['Test', direct + '/PRIVATE'], ok=False)
        for code in ['502', '403']:
            self.assertIn(code, payload['error'])
        self.assertNotIn('PRIVATE', str(payload))

    def test_invalid_proxy_preserves_direct_error_without_tokens(self):
        direct, _ = self.subscription_server(status=502)
        self.h.env.update(http_proxy='invalid://PRIVATE', no_proxy='')
        payload = self.h.worker('add', ['Test', direct + '/PRIVATE'], ok=False)
        self.assertIn('502', payload['error'])
        self.assertIn('代理地址无效', payload['error'])
        self.assertNotIn('PRIVATE', str(payload))

    def test_rejects_webpage_before_core_validation(self):
        url, _ = self.subscription_server(b'<html>SECRET</html>')
        error = self.h.worker('add', ['Web', url], ok=False)['error']
        self.assertIn('网页', error)
        self.assertNotIn('SECRET', error)

    def test_legacy_config_survives_mode_and_add(self):
        path = self.h.root / 'conf/config.yaml'
        path.parent.mkdir()
        path.write_bytes(b'legacy: configuration')
        for action, args in [('set_mode', ['direct']), ('add', ['Test', 'https://example.invalid/'])]:
            result = self.h.worker(action, args, ok=False)
            self.assertIn('旧配置', result['error'])
            self.assertEqual(path.read_bytes(), b'legacy: configuration')
            self.assertFalse((self.h.root / 'runtime/mvp/state.json').exists())

    def test_rejects_invalid_actions_arguments_and_oversized_requests(self):
        for action, args in [('_load', []), ('add', ['one']), ('use', [None]),
                             ('delays', [['node'] * 101]), ('set_mode', ['wrong'])]:
            payload = self.h.worker(action, args, ok=False)
            self.assertNotIn('Traceback', json.dumps(payload))
        result = subprocess.run(self.h.command, input='x' * 65537 + '\n', env=self.h.env,
                                capture_output=True, text=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(json.loads(result.stdout)['ok'])

    def test_status_and_environment_work_without_path_or_python(self):
        env = dict(self.h.env, PATH='/nonexistent')
        self.assertEqual(self.h.worker('status', env=env)['core_state'], 'stopped')
        result = self.h.cli('env', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('export http_proxy=', result.stdout)
        self.assertNotIn('Python', result.stdout)
        self.assertEqual(self.h.cli('off', env=env).returncode, 0)

    def test_non_interactive_menu_fails_promptly(self):
        result = self.h.cli('menu')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('交互终端', result.stderr)

    def test_foreign_pid_is_never_signalled(self):
        target = self.h.root / 'runtime/mihomo.pid'
        target.parent.mkdir(parents=True)
        target.write_text(str(os.getpid()))
        self.h.worker('stop', ok=False)
        self.assertFalse(target.exists())
        os.kill(os.getpid(), 0)


@unittest.skipUnless(CORE and sys.platform == 'linux', 'requires real Linux Mihomo')
class RealChain(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='clash-rust-chain-')
        self.addCleanup(self.temp.cleanup)
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Fixture)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.url = f'http://127.0.0.1:{self.server.server_port}'
        Fixture.sources = {'/one': self.provider('Local One'), '/two': self.provider('本地 二'),
                           '/bad': b'not: a provider', '/reserved': self.provider('AUTO')}
        Fixture.slow_started.clear()
        self.h = Harness(Path(self.temp.name) / 'app')
        self.addCleanup(lambda: self.h.worker('stop'))

    def provider(self, name):
        return json.dumps({'proxies': [{'name': name, 'type': 'http', 'server': '127.0.0.1',
                                       'port': self.server.server_port}]}).encode()

    def add(self):
        self.h.worker('add', ['Main', self.url + '/one'])
        return self.h.state()['active_id']

    def test_interactive_latency_progress_matches_the_final_worker_result(self):
        self.add()
        self.h.worker('ensure')
        result = subprocess.run(self.h.command, input=json.dumps({'action': 'delays_all', 'progress': True}),
                                env=self.h.env, text=True, capture_output=True, timeout=20, check=True)
        samples = [json.loads(line) for line in result.stderr.splitlines()]
        self.assertEqual([(name, total) for name, _, total in samples], [('AUTO', 2), ('Local One', 2)])
        self.assertEqual({name: value for name, value, _ in samples}, json.loads(result.stdout)['result'])
        rejected = subprocess.run(self.h.command, env=self.h.env, text=True, capture_output=True, timeout=5,
                                  input=json.dumps({'action': 'delays_all', 'progress': True, 'args': ['extra']}))
        self.assertEqual(rejected.returncode, 1)
        self.assertFalse(json.loads(rejected.stdout)['ok'])
        self.assertEqual(rejected.stderr, '')

    def test_subscription_formats_survive_live_update_and_failed_edit(self):
        name = '🇭🇰 HK 01'
        node = json.loads(self.provider(name))['proxies'][0]
        forms = [
            ('Proxy: ' + json.dumps([node])).encode(),
            ('  - ' + json.dumps(node, ensure_ascii=False) + '\n  - ' + json.dumps(dict(node, name='Second'))).encode(),
            json.dumps([node]).encode(),
            base64.urlsafe_b64encode(self.provider(name)).rstrip(b'='),
        ]
        url = self.url + '/formats?token=TEST&flag=1'
        link = 'clash://install-config?' + urllib.parse.urlencode({'url': url})
        path = '/formats?token=TEST&flag=1'
        Fixture.sources[path] = forms[0]
        self.h.worker('add', ['Mixed', link])
        self.assertEqual(self.h.state()['subscriptions'][0]['url'], url)
        self.h.worker('add', ['Duplicate', url], ok=False)
        self.h.worker('ensure')
        self.h.worker('select', [name])
        identity = self.h.state()['active_id']
        for body in forms[1:]:
            Fixture.sources[path] = body
            self.h.worker('update', [identity])
            self.assertEqual(self.h.api('/proxies/PROXY')['now'], name)
            self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')
        before = self.h.state()
        config = self.h.root / 'conf/config.yaml'
        original = config.read_bytes()
        self.h.worker('edit', [identity, self.url + '/bad'], ok=False)
        self.assertEqual(self.h.state(), before)
        self.assertEqual(config.read_bytes(), original)
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_legacy_url_name_is_hidden_but_still_updatable(self):
        name = 'https://example.org/PRIVATE'
        error = self.h.worker('add', [name, self.url + '/one'], ok=False)
        self.assertIn('名称不能包含', error['error'])
        self.assertNotIn('PRIVATE', str(error))
        active = self.add()
        state = self.h.state()
        state['subscriptions'][0]['name'] = name
        (self.h.root / 'runtime/mvp/state.json').write_text(json.dumps(state))
        self.h.worker('update', [active])
        self.h.worker('edit', [active, self.url + '/two'])
        self.assertEqual(self.h.state()['subscriptions'][0]['name'], name)
        self.assertNotIn('PRIVATE', str(self.h.worker('status')))

    def test_meta_negotiation_and_committed_cache_retirement(self):
        Fixture.sources['/negotiated'] = self.provider('Original')
        self.h.worker('add', ['Example', self.url + '/negotiated'])
        sub = self.h.state()['subscriptions'][0]
        old = self.h.root / 'conf' / sub['cache']
        self.assertEqual(old.stat().st_mode & 0o777, 0o600)
        self.h.worker('update', [sub['id']])
        self.assertTrue(old.exists())
        self.h.worker('edit', [sub['id'], self.url + '/bad'], ok=False)
        self.assertTrue(old.exists())
        snapshot = self.h.worker('backup_create')
        self.h.worker('edit', [sub['id'], self.url + '/two'])
        self.assertFalse(old.exists())
        new = self.h.root / 'conf' / self.h.state()['subscriptions'][0]['cache']
        self.h.worker('remove', [sub['id']])
        self.assertFalse(new.exists())
        self.h.worker('backup_restore', [snapshot])
        self.assertEqual(old.read_bytes(), Fixture.sources['/negotiated'])

    def test_plain_and_base64_uris(self):
        nodes = b'vless://12345678-1234-4321-8123-123456789abc@127.0.0.1:443?type=tcp&security=none#Test\ntrojan://example@127.0.0.1:443#Demo'
        for i, body in enumerate([nodes, base64.encodebytes(nodes)]):
            path = f'/uri{i}'
            Fixture.sources[path] = body
            self.h.worker('add', [f'Links{i}', self.url + path])
            self.assertEqual(self.h.state()['subscriptions'][i]['nodes'], ['Test', 'Demo'])

    def test_delete_only_subscription_stops_core_and_allows_adding_again(self):
        identity = self.add()
        self.h.worker('ensure')
        self.h.worker('remove', [identity])
        self.assertFalse(self.h.worker('status')['running'])
        self.assertIsNone(self.h.state()['active_id'])
        self.assertEqual(self.h.state()['subscriptions'], [])
        self.assertFalse((self.h.root / 'conf/config.yaml').exists())
        self.add()
        self.h.worker('ensure')
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_cold_start_accepts_first_request_without_retry(self):
        self.add()
        for mode in ('rule', 'direct', 'global'):
            with self.subTest(mode=mode):
                self.h.worker('set_mode', [mode])
                self.h.worker('ensure')
                result = self.h.traffic(self.url + '/proof') if mode == 'direct' else self.h.traffic()
                self.assertEqual(result, b'UPSTREAM_OK')
                self.assertEqual(self.h.api('/configs')['mode'], mode)
                self.h.worker('stop')

    def test_delete_active_subscription_switches_to_remaining_subscription(self):
        first = self.add()
        self.h.worker('add', ['Backup', self.url + '/two'])
        second = self.h.state()['subscriptions'][1]['id']
        self.h.worker('ensure')
        self.h.worker('remove', [first])
        self.assertEqual(self.h.state()['active_id'], second)
        self.assertTrue(self.h.worker('status')['running'])
        self.assertEqual(self.h.api('/providers/proxies/subscription')['proxies'][0]['name'], '本地 二')
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_rejected_restore_preserves_only_backup_and_legacy_config(self):
        active = self.add()
        cache = self.h.root / 'conf' / self.h.state()['subscriptions'][0]['cache']
        self.h.worker('backup_keep', ['1'])
        snapshot = self.h.worker('backup_create')
        self.h.worker('remove', [active])
        config = self.h.root / 'conf/config.yaml'
        config.write_bytes(b'legacy: configuration')
        error = self.h.worker('backup_restore', [snapshot], ok=False)
        self.assertIn('旧配置', error['error'])
        self.assertEqual(self.h.worker('backup_list'), [snapshot])
        self.assertFalse(cache.exists())
        self.assertEqual(config.read_bytes(), b'legacy: configuration')

    def test_failed_restore_keeps_snapshot_until_core_validation_succeeds(self):
        self.add()
        self.h.worker('backup_keep', ['1'])
        snapshot = self.h.worker('backup_create')
        self.h.worker('set_mode', ['direct'])
        core = self.h.root / 'bin/mihomo'
        core.chmod(0o600)
        self.h.worker('backup_restore', [snapshot], ok=False)
        self.assertIn(snapshot, self.h.worker('backup_list'))
        self.assertEqual(self.h.state()['mode'], 'direct')
        core.chmod(0o755)
        self.h.worker('backup_restore', [snapshot])
        self.assertEqual(self.h.state()['mode'], 'rule')
        self.assertEqual(len(self.h.worker('backup_list')), 1)

    def test_backup_rejects_absolute_directory_and_oversized_cache(self):
        self.add()
        state = self.h.state()
        item = state['subscriptions'][0]
        path = self.h.root / 'conf' / item['cache']
        original = item['cache']
        item['cache'] = str(path)
        state_path = self.h.root / 'runtime/mvp/state.json'
        state_path.write_text(json.dumps(state))
        def rejected():
            result = self.h.worker('backup_create', ok=False)
            self.assertIn('缓存路径无效', result['error'])
        rejected()
        item['cache'] = original
        state_path.write_text(json.dumps(state))
        with path.open('wb') as file:
            file.truncate(10 * 1024 * 1024 + 1)
        rejected()
        path.unlink()
        path.mkdir()
        rejected()
        self.assertEqual(self.h.worker('backup_list'), [])

    def test_backup_restores_running_configuration_and_different_controller_secret(self):
        self.add()
        self.h.worker('select', ['Local One'])
        self.h.worker('ensure')
        original = self.h.state()
        name = self.h.worker('backup_create')
        self.h.worker('set_mode', ['global'])
        Fixture.sources['/one'] = self.provider('Changed')
        self.h.worker('update', [original['active_id']])
        self.h.worker('backup_restore', [name])
        self.assertEqual(self.h.state()['mode'], 'rule')
        self.assertEqual(self.h.api('/proxies/PROXY')['now'], 'Local One')
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')
        other = Harness(Path(self.temp.name) / 'backup-source')
        other.worker('add', ['Other', self.url + '/two'])
        name = other.worker('backup_create')
        source = other.root / 'runtime/mvp/backups' / name
        (self.h.root / 'runtime/mvp/backups' / name).write_bytes(source.read_bytes())
        self.h.worker('backup_restore', [name])
        self.assertNotEqual(self.h.state()['secret'], original['secret'])
        self.assertEqual(self.h.state()['secret'], other.state()['secret'])
        self.assertTrue(self.h.worker('status')['running'])
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_bulk_update_retains_failed_subscription_backs_up_and_skips_before_due(self):
        self.add()
        self.h.worker('add', ['Backup', self.url + '/two'])
        self.h.worker('ensure')
        original = self.h.state()['subscriptions'][0]
        Fixture.sources['/one'] = b'bad: provider'
        Fixture.sources['/two'] = self.provider('Updated Backup')
        self.h.worker('update_all', ok=False)
        self.assertEqual(self.h.state()['subscriptions'][0], original)
        self.assertEqual(self.h.state()['subscriptions'][1]['nodes'], ['Updated Backup'])
        self.assertTrue(self.h.worker('backup_list'))
        status = json.loads(self.h.cli('subscription', 'status').stdout)
        self.assertEqual(status['last_run']['failed'], 1)
        self.assertNotIn(self.url, json.dumps(status))
        self.assertTrue(self.h.worker('status')['running'])
        settings = self.h.root / 'runtime/mvp/settings.json'
        settings.write_text(json.dumps({'version': 1, 'update_interval_secs': 21600,
                                       'backup_before_update': True, 'backup_keep': 10}))
        before = (self.h.root / 'runtime/mvp/state.json').read_bytes()
        self.assertIn('尚未到', self.h.worker('update_due'))
        self.assertEqual((self.h.root / 'runtime/mvp/state.json').read_bytes(), before)

    def run_scenario(self, h):
        h.worker('add', ['Main', self.url + '/one'])
        first = h.state()['active_id']
        h.worker('add', ['Backup', self.url + '/two'])
        second = h.state()['subscriptions'][1]['id']
        self.assertEqual(h.state()['active_id'], first)
        h.worker('select', ['Local One'])
        h.worker('ensure')
        self.assertTrue(h.worker('status')['running'])
        self.assertEqual(h.api('/proxies/PROXY')['now'], 'Local One')
        h.worker('set_mode', ['global'])
        self.assertEqual(h.api('/configs')['mode'], 'global')
        self.assertEqual(h.api('/proxies/GLOBAL')['now'], 'PROXY')
        self.assertEqual(h.traffic(), b'UPSTREAM_OK')
        h.worker('use', [second])
        h.worker('select', ['本地 二'])
        self.assertEqual(h.api('/proxies/PROXY')['now'], '本地 二')
        self.assertEqual(h.traffic(), b'UPSTREAM_OK')
        h.worker('use', [first])
        self.assertEqual(h.api('/proxies/PROXY')['now'], 'Local One')
        before = (h.root / 'runtime/mvp/state.json').read_bytes()
        config = (h.root / 'conf/config.yaml').read_bytes()
        h.worker('edit', [first, self.url + '/bad'], ok=False)
        self.assertEqual((h.root / 'runtime/mvp/state.json').read_bytes(), before)
        self.assertEqual((h.root / 'conf/config.yaml').read_bytes(), config)
        self.assertEqual(h.traffic(), b'UPSTREAM_OK')
        h.worker('remove', ['missing'], ok=False)
        h.worker('add', ['Main', self.url + '/two'], ok=False)
        h.worker('add', ['Other', self.url + '/one'], ok=False)
        h.worker('add', ['Reserved', self.url + '/reserved'], ok=False)
        Fixture.sources['/one'] = self.provider('Replacement')
        h.worker('update', [first])
        self.assertEqual(h.api('/proxies/PROXY')['now'], 'AUTO')
        h.worker('select', ['Replacement'])
        h.worker('restart')
        self.assertEqual(h.api('/proxies/PROXY')['now'], 'Replacement')
        self.assertEqual(h.traffic(), b'UPSTREAM_OK')
        h.worker('stop')
        self.assertFalse(h.worker('status')['running'])
        h.worker('ensure')
        self.assertEqual(h.api('/proxies/PROXY')['now'], 'Replacement')
        h.worker('remove', [second])
        self.assertEqual(len(h.state()['subscriptions']), 1)
        env = dict(h.env, PATH='/nonexistent')
        self.assertTrue(h.worker('status', env=env)['running'])
        status = h.worker('status')
        self.assertNotIn('url', status['subscriptions'][0])
        self.assertNotIn('cache', status['subscriptions'][0])
        h.worker('stop')
        return (status['name'], status['mode'], status['node'], status['subscriptions'][0]['nodes'])

    def test_real_traffic_switch_update_restart_and_offline_runtime(self):
        self.run_scenario(self.h)

    def test_cancel_before_commit_preserves_configuration(self):
        self.add()
        state = (self.h.root / 'runtime/mvp/state.json').read_bytes()
        config = (self.h.root / 'conf/config.yaml').read_bytes()
        process = subprocess.Popen(self.h.command, env=self.h.env, stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        process.stdin.write(json.dumps({'action': 'edit', 'args': [self.h.state()['active_id'], self.url + '/slow']}) + '\n')
        process.stdin.flush()
        self.assertTrue(Fixture.slow_started.wait(5))
        process.send_signal(signal.SIGINT)
        output, _ = process.communicate(timeout=10)
        self.assertTrue(json.loads(output)['cancelled'])
        self.assertEqual((self.h.root / 'runtime/mvp/state.json').read_bytes(), state)
        self.assertEqual((self.h.root / 'conf/config.yaml').read_bytes(), config)
        self.assertFalse((self.h.root / 'runtime/mvp/transaction.json').exists())

    def test_subscription_fetch_falls_back_to_shell_proxy_but_controller_remains_direct(self):
        self.h.env.update(http_proxy=self.url, https_proxy=self.url, no_proxy='', NO_PROXY='')
        self.h.worker('add', ['Proxied', 'http://subscription.invalid/one'])
        self.h.worker('ensure')
        self.assertTrue(self.h.worker('status')['running'])
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_subscription_add_and_update_prefer_direct_with_broken_shell_proxy(self):
        self.h.env.update({key: 'http://127.0.0.1:1' for key in PROXY_KEYS})
        self.h.env.update(no_proxy='', NO_PROXY='')
        self.add()
        self.h.worker('ensure')
        self.h.worker('add', ['New', self.url + '/two'])
        self.h.cli('subscription', 'update', check=True)
        self.assertEqual(len(self.h.state()['subscriptions']), 2)
        self.assertTrue(self.h.worker('status')['running'])
        self.assertEqual(self.h.env['http_proxy'], 'http://127.0.0.1:1')

    def test_failed_forwarding_stops_new_core_and_retains_recovery_journal(self):
        self.add()
        state = self.h.state()
        config = (self.h.root / 'conf/config.yaml').read_text()
        journal = self.h.root / 'runtime/mvp/transaction.json'
        # A persistent reject rule still leaves the controller reachable.
        # Keep the listener ports unchanged so this exercises the forwarding deadline.
        broken = json.loads(config)
        broken['rules'] = ['MATCH,REJECT']
        record = dict(state=state, config=json.dumps(broken), running=True, had_state=True)
        journal.write_text(json.dumps(record))
        start = time.monotonic()
        failure = self.h.worker('ensure', ok=False)
        self.assertIn('本地代理尚未就绪', failure['error'])
        self.assertLess(time.monotonic() - start, 12)
        self.assertFalse((self.h.root / 'runtime/mihomo.pid').exists())
        self.assertFalse(self.h.worker('status')['running'])
        self.assertTrue(journal.exists())
        self.assertEqual(self.h.state(), state)
        record['config'] = config
        journal.write_text(json.dumps(record))
        self.h.worker('ensure')
        self.assertFalse(journal.exists())
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_interrupted_transaction_recovers_old_selection(self):
        self.add()
        self.h.worker('ensure')
        old = self.h.state()
        config = (self.h.root / 'conf/config.yaml').read_text()
        record = {'state': old, 'config': config, 'running': True, 'had_state': True}
        journal = self.h.root / 'runtime/mvp/transaction.json'
        journal.write_text(json.dumps(record))
        self.h.worker('set_mode', ['global'])
        self.assertFalse(journal.exists())
        self.assertEqual(self.h.api('/configs')['mode'], 'global')
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')

    def test_occupied_port_and_corrupt_cache_do_not_start_or_stop_core(self):
        self.add()
        port = int(self.h.env['CLASH_HTTP_PROXY'].rsplit(':', 1)[1])
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', port))
            listener.listen()
            self.h.worker('ensure', ok=False)
        self.h.worker('ensure')
        item = self.h.state()['subscriptions'][0]
        (self.h.root / 'conf' / item['cache']).write_bytes(b'damaged')
        self.h.worker('restart', ok=False)
        self.assertTrue(self.h.worker('status')['running'])

    def test_plain_menu_adds_subscription_hides_url_and_applies_mode(self):
        master, slave = pty.openpty()
        env = dict(self.h.env, TERM='xterm-256color')
        def session():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        process = subprocess.Popen([str(BINARY), '--root', str(self.h.root), 'menu', '--plain'],
                                   env=env, stdin=slave, stdout=slave, stderr=slave, preexec_fn=session)
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        def cleanup():
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
        self.addCleanup(cleanup)
        output = bytearray()
        history = bytearray()
        def wait_for(value):
            deadline = time.monotonic() + 5
            expected = value.encode()
            while expected not in output and time.monotonic() < deadline:
                if select.select([master], [], [], .05)[0]:
                    chunk = os.read(master, 65536)
                    output.extend(chunk)
                    history.extend(chunk)
            self.assertIn(expected, output)
            output.clear()
        wait_for('请输入编号')
        os.write(master, b'3\n')
        wait_for('输入编号查看详情')
        os.write(master, b'a\n')
        wait_for('为订阅起一个名称')
        os.write(master, '文本订阅\n'.encode())
        wait_for('请输入订阅地址')
        time.sleep(.1)  # Wait until the prompt has switched the tty to hidden input.
        Fixture.sources['/one?token=PLAIN_SECRET'] = self.provider('Plain Node')
        os.write(master, ('\x1b[200~' + self.url + '/one?token=PLAIN_SECRET\n\x1b[201~\r').encode())
        wait_for('已添加并设为当前订阅')
        self.assertNotIn(b'PLAIN_SECRET', history)
        os.write(master, b'0\n')
        wait_for('3 订阅 / 4 诊断 / 0 退出')
        os.write(master, b'2\n')
        wait_for('默认规则')
        os.write(master, b'2\n')
        wait_for('模式已保存')
        os.write(master, b'0\n')
        process.wait(timeout=5)
        self.assertEqual(process.returncode, 0)
        self.assertEqual(self.h.state()['mode'], 'global')
        self.assertEqual(self.h.state()['subscriptions'][0]['name'], '文本订阅')

    @unittest.skipUnless(os.environ.get('MIHOMO_TEST_ARCHIVE'), 'optional offline core archive')
    def test_core_installs_offline_without_path_and_then_reuses_existing_file(self):
        (self.h.root / 'bin/mihomo').unlink()
        env = dict(self.h.env, PATH='/nonexistent', MIHOMO_ARCHIVE=os.environ['MIHOMO_TEST_ARCHIVE'])
        result = self.h.cli('install', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        target = self.h.root / 'bin/mihomo'
        before = target.stat().st_mtime_ns
        env['MIHOMO_ARCHIVE'] = '/does/not/exist'
        result = self.h.cli('install', env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('无需下载', result.stdout)
        self.assertEqual(target.stat().st_mtime_ns, before)

    def test_import_and_upgrade_running_install_preserve_traffic_and_core(self):
        self.add()
        prefix = Path(self.temp.name) / 'migrated'
        installed = prefix / 'clash'
        result = subprocess.run([str(BINARY), 'self-install', '--prefix', str(prefix),
                                 '--import-data', str(self.h.root), '--core', str(CORE), '--no-shell'],
                                env=self.h.env, text=True, capture_output=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((prefix / 'runtime/mvp/state.json').read_bytes(),
                         (self.h.root / 'runtime/mvp/state.json').read_bytes())
        def cli(*args):
            return subprocess.run([str(installed), *args], env=dict(self.h.env, PATH='/nonexistent'),
                                  capture_output=True, text=True, timeout=30)
        self.addCleanup(lambda: cli('stop'))
        self.assertEqual(cli('start').returncode, 0)
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')
        archive = Path(self.temp.name) / 'thin-update.tar.gz'
        info = json.loads(subprocess.check_output([str(BINARY), '--build-info']))
        with tarfile.open(archive, 'w:gz', format=tarfile.USTAR_FORMAT) as tar:
            for name, body in [('clash', BINARY.read_bytes()), ('BUILD.json', json.dumps({
                    'implementation': 'rust', 'version': info['version'], 'architecture': info['arch']}).encode()),
                               ('LICENSE', b'project license'), ('licenses/dependency/LICENSE', b'dependency license')]:
                entry = tarfile.TarInfo(name)
                entry.size = len(body)
                tar.addfile(entry, io.BytesIO(body))
        before = (prefix / 'bin/mihomo').read_bytes()
        result = cli('upgrade', '--archive', str(archive), '--sha256', hashlib.sha256(archive.read_bytes()).hexdigest())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((prefix / 'bin/mihomo').read_bytes(), before)
        self.assertEqual(self.h.traffic(), b'UPSTREAM_OK')
        self.assertIn('运行中', cli('status').stdout)


class Distribution(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='clash-rust-install-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.prefix = self.root / 'installed'
        self.env = dict(os.environ, HOME=str(self.root / 'home'), SHELL='/bin/bash')
        self.env['PATH'] = os.environ.get('PATH', '')
        Path(self.env['HOME']).mkdir()
        self.install()

    def install(self):
        result = subprocess.run([str(BINARY), 'self-install', '--prefix', str(self.prefix), '--skip-core', '--no-shell'],
                                env=self.env, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)

    def cli(self, *args):
        return subprocess.run([str(self.prefix / 'clash'), *args], env=self.env, capture_output=True, text=True, timeout=20)

    def fake_crontab(self):
        bin_dir = self.root / 'fake-bin'
        bin_dir.mkdir()
        program = bin_dir / 'crontab'
        program.write_text('#!' + sys.executable + '\n' + '''import os, sys
from pathlib import Path
p = Path(os.environ['TEST_CRONTAB_FILE'])
if sys.argv[1] == '-l':
    print(p.read_text(), end='')
elif os.environ.get('TEST_CRONTAB_FAIL'):
    sys.exit(1)
else:
    p.write_text(sys.stdin.read())
''')
        program.chmod(0o755)
        contents = self.root / 'crontab'
        contents.write_text('# original\n0 1 * * * /bin/true\n')
        self.env.update(TEST_CRONTAB_FILE=str(contents), PATH=str(bin_dir) + ':' + self.env['PATH'])
        return contents

    def test_auto_update_configures_only_its_cron_job_and_uninstall_removes_it(self):
        cron = self.fake_crontab()
        original = cron.read_text()
        for _ in range(2):
            result = self.cli('subscription', 'auto-update', '6h')
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(cron.read_text().count('subscription update-due'), 1)
        self.assertIn(original, cron.read_text())
        self.assertEqual(json.loads(self.cli('subscription', 'status').stdout)['settings']['update_interval_secs'], 21600)
        self.env['TEST_CRONTAB_FAIL'] = '1'
        self.assertNotEqual(self.cli('subscription', 'auto-update', '12h').returncode, 0)
        self.assertEqual(json.loads(self.cli('subscription', 'status').stdout)['settings']['update_interval_secs'], 21600)
        self.env.pop('TEST_CRONTAB_FAIL')
        self.assertNotEqual(self.cli('subscription', 'auto-update', '1m').returncode, 0)
        self.assertEqual(self.cli('uninstall').returncode, 0)
        self.assertEqual(cron.read_text(), original)

    def test_backup_retention_private_files_and_invalid_archive_rejection(self):
        self.assertEqual(self.cli('backup', 'keep', '1').returncode, 0)
        first = self.cli('backup', 'create').stdout.strip()
        second = self.cli('backup', 'create').stdout.strip()
        self.assertNotEqual(first, second)
        self.assertEqual(json.loads(self.cli('backup', 'list').stdout), [second])
        folder = self.prefix / 'runtime/mvp/backups'
        self.assertEqual((folder / second).stat().st_mode & 0o777, 0o600)
        self.assertNotEqual(self.cli('backup', 'restore', '../../escape').returncode, 0)
        malicious = folder / 'backup-malicious.tar.gz'
        with tarfile.open(malicious, 'w:gz') as tar:
            entry = tarfile.TarInfo('../escape')
            entry.size = 4
            tar.addfile(entry, io.BytesIO(b'evil'))
        self.assertNotEqual(self.cli('backup', 'restore', malicious.name).returncode, 0)
        self.assertFalse((self.prefix / 'runtime/mvp/escape').exists())

    def archive(self, malicious=False, offline=False, core=None):
        target = self.root / 'update.tar.gz'
        info = json.loads(subprocess.check_output([str(BINARY), '--build-info']))
        with tarfile.open(target, 'w:gz', format=tarfile.USTAR_FORMAT) as archive:
            for name, data in [('clash', BINARY.read_bytes()), ('BUILD.json', json.dumps({
                'implementation': 'rust', 'version': info['version'], 'architecture': info['arch'],
                'offline': offline}).encode()),
                               ('LICENSE', b'project license'),
                               ('licenses/dependency/LICENSE', b'dependency license')]:
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))
            if core is not None:
                entry = tarfile.TarInfo('mihomo.gz')
                entry.size = len(core)
                archive.addfile(entry, io.BytesIO(core))
            if malicious:
                entry = tarfile.TarInfo('conf/config.yaml')
                entry.size = 4
                archive.addfile(entry, io.BytesIO(b'evil'))
        return target, hashlib.sha256(target.read_bytes()).hexdigest()

    def test_offline_package_missing_or_corrupt_core_fails_without_download(self):
        for core, message in ((None, '离线包缺少'), (b'corrupt core', 'SHA-256')):
            archive, checksum = self.archive(offline=True, core=core)
            prefix = self.root / 'offline-rejected'
            # A network fallback would try this absent file instead of the bundled core.
            env = dict(self.env, MIHOMO_ARCHIVE=str(self.root / 'must-not-read.gz'))
            result = subprocess.run([str(BINARY), 'self-install', '--prefix', str(prefix), '--no-shell',
                                     '--archive', str(archive), '--sha256', checksum],
                                    env=env, text=True, capture_output=True, timeout=10)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(message, result.stderr)
            self.assertFalse(prefix.exists())

    def test_archive_install_preserves_licenses_and_rejects_invalid_packages(self):
        archive, checksum = self.archive()
        prefix = self.root / 'from-archive'
        command = [str(BINARY), 'self-install', '--prefix', str(prefix), '--skip-core', '--no-shell',
                   '--archive', str(archive)]
        for options in ([], ['--sha256', '0' * 64]):
            result = subprocess.run(command + options, env=self.env, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(prefix.exists())
        result = subprocess.run(command + ['--sha256', checksum], env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((prefix / 'licenses/dependency/LICENSE').read_bytes(), b'dependency license')
        self.assertEqual((prefix / 'LICENSE').read_bytes(), b'project license')
        malicious, checksum = self.archive(malicious=True)
        other = self.root / 'rejected-archive'
        result = subprocess.run([str(BINARY), 'self-install', '--prefix', str(other), '--skip-core', '--no-shell',
                                 '--archive', str(malicious), '--sha256', checksum],
                                env=self.env, text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(other.exists())

    def bootstrap(self, prefix, *args, env=None):
        installer = Path(__file__).resolve().parents[2] / 'install.sh'
        return subprocess.run(['/bin/bash', str(installer), '--prefix', str(prefix), '--no-shell', *args],
                              env=env or self.env, text=True, capture_output=True, timeout=40)

    @unittest.skipUnless(sys.platform == 'linux' and platform.machine() == 'x86_64', 'Linux x86_64 bootstrap')
    def test_bootstrap_prefers_complete_package_and_respects_explicit_mirrors(self):
        # Capture the first download and fail closed without contacting any real site.
        curl = self.root / 'curl'
        curl.write_text('#!/bin/bash\nprintf "%s\\n" "$@" > "$REQUEST"\nexit 22\n')
        curl.chmod(0o755)
        request = self.root / 'request'
        env = dict(self.env, PATH=str(self.root) + ':' + self.env['PATH'], REQUEST=str(request))
        version = json.loads(subprocess.check_output([str(BINARY), '--build-info']))['version']
        tag = 'rust-v' + version
        name = 'clash-linux-rust-x86_64-unknown-linux-gnu'
        for repo, base, expected in [
            ('', '', f'https://sub.lzt23.com/clash/{tag}/{name}-offline.tar.gz'),
            ('example/repo', '', f'https://github.com/example/repo/releases/download/{tag}/{name}.tar.gz'),
            ('example/repo', 'https://example.org/files/', f'https://example.org/files/{name}.tar.gz'),
        ]:
            env.update(CLASH_INSTALL_REPOSITORY=repo, CLASH_INSTALL_BASE_URL=base)
            result = self.bootstrap(self.root / 'target', env=env)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual([s for s in request.read_text().splitlines() if s.startswith('https:')], [expected])
            self.assertFalse((self.root / 'target').exists())
            request.unlink()

    @unittest.skipUnless(sys.platform == 'linux' and platform.machine() == 'x86_64', 'Linux x86_64 bootstrap')
    def test_bootstrap_offline_install_and_repeat_upgrade_preserve_data(self):
        archive, checksum = self.archive()
        prefix = self.root / 'bootstrap install with spaces'
        result = self.bootstrap(prefix, '--archive', str(archive), '--skip-core')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(prefix.exists())
        result = self.bootstrap(prefix, '--archive', str(archive), '--sha256', '0' * 64, '--skip-core')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(prefix.exists())
        archive.with_suffix(archive.suffix + '.sha256').write_text(checksum + '  update.tar.gz\n')
        result = self.bootstrap(prefix, '--archive', str(archive), '--skip-core')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((prefix / 'python').exists())
        self.assertTrue((prefix / 'licenses/dependency/LICENSE').is_file())
        (prefix / 'conf').mkdir()
        (prefix / 'conf/keep').write_text('unchanged')
        result = self.bootstrap(prefix, '--archive', str(archive))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((prefix / 'conf/keep').read_text(), 'unchanged')
        self.assertTrue(prefix.with_name('.' + prefix.name + '.rust-previous').is_dir())
        malicious, bad_sum = self.archive(malicious=True)
        rejected = self.root / 'invalid bootstrap'
        result = self.bootstrap(rejected, '--archive', str(malicious), '--sha256', bad_sum, '--skip-core')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(rejected.exists())

    @unittest.skipUnless(sys.platform == 'linux' and platform.machine() == 'x86_64', 'Linux x86_64 bootstrap')
    def test_bootstrap_https_download_checksum_and_transport_rules(self):
        archive, checksum = self.archive()
        cert, key = self.root / 'cert.pem', self.root / 'key.pem'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1,DNS:localhost',
                        '-keyout', str(key), '-out', str(cert)],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        name = 'clash-linux-rust-x86_64-unknown-linux-gnu.tar.gz'
        files = {'/' + name: archive.read_bytes(), '/' + name + '.sha256': (checksum + '  ' + name + '\n').encode()}
        requests = []

        class Release(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append(self.path)
                if self.path.startswith('/redirect/'):
                    self.send_response(302)
                    self.send_header('Location', 'http://127.0.0.1/blocked')
                    self.end_headers()
                    return
                body = files.get(self.path)
                self.send_response(200 if body is not None else 404)
                body = body or b'not found'
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Release)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f'https://127.0.0.1:{server.server_port}'
            env = {k: v for k, v in self.env.items() if k not in PROXY_KEYS}
            env.update(CLASH_INSTALL_BASE_URL=base, CURL_CA_BUNDLE=str(cert))
            prefix = self.root / 'downloaded'
            result = self.bootstrap(prefix, '--skip-core', env=env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(requests, ['/' + name, '/' + name + '.sha256'])
            self.assertTrue((prefix / 'licenses/dependency/LICENSE').is_file())
            rejected = self.root / 'rejected-download'
            files['/' + name + '.sha256'] = ('0' * 64 + '  ' + name + '\n').encode()
            result = self.bootstrap(rejected, '--skip-core', env=env)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(rejected.exists())
            for url in (base.replace('https:', 'http:'), base + '/redirect'):
                result = self.bootstrap(rejected, '--skip-core', env=dict(env, CLASH_INSTALL_BASE_URL=url))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(rejected.exists())
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)

    def test_install_contains_no_python_and_refuses_existing_directory(self):
        self.assertFalse((self.prefix / 'python').exists())
        result = subprocess.run([str(BINARY), 'self-install', '--prefix', str(self.prefix), '--skip-core'],
                                env=self.env, text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.cli('status').returncode, 0)

    def test_shell_integration_and_proxy_cleanup(self):
        self.assertEqual(self.cli('shell-init', '--shell', 'bash').returncode, 0)
        self.assertEqual(self.cli('shell-init', '--shell', 'bash').returncode, 0)
        rc = (Path(self.env['HOME']) / '.bashrc').read_text()
        self.assertEqual(rc.count('# >>> clash_linux shell integration >>>'), 1)
        script = 'source "$1"; export http_proxy=old ALL_PROXY=old; clash off; test -z "${http_proxy+x}"; test -z "${ALL_PROXY+x}"'
        result = subprocess.run(['/bin/bash', '-c', script, 'bash', str(self.prefix / 'env.sh')], env=self.env, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.cli('shell-uninstall', '--shell', 'bash').returncode, 0)
        self.assertNotIn('# >>> clash_linux shell integration >>>', (Path(self.env['HOME']) / '.bashrc').read_text())

    def test_offline_upgrade_preserves_data_and_core_then_rolls_back(self):
        (self.prefix / 'conf').mkdir()
        (self.prefix / 'conf/custom').write_text('keep')
        (self.prefix / 'bin').mkdir(exist_ok=True)
        (self.prefix / 'bin/mihomo').write_text('core unchanged')
        archive, checksum = self.archive()
        result = self.cli('upgrade', '--archive', str(archive), '--sha256', checksum)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.prefix / 'conf/custom').read_text(), 'keep')
        self.assertEqual((self.prefix / 'bin/mihomo').read_text(), 'core unchanged')
        result = self.cli('rollback')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.prefix / 'conf/custom').read_text(), 'keep')
        self.assertEqual((self.prefix / 'bin/mihomo').read_text(), 'core unchanged')

    def test_rejects_bad_checksum_and_archive_data_overwrite(self):
        archive, checksum = self.archive(malicious=True)
        original = (self.prefix / 'clash').read_bytes()
        for value in ('0' * 64, checksum):
            result = self.cli('upgrade', '--archive', str(archive), '--sha256', value)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((self.prefix / 'clash').read_bytes(), original)
            self.assertFalse((self.prefix / 'conf/config.yaml').exists())

    def test_uninstall_preserves_data_and_reinstall_restores_it(self):
        (self.prefix / 'conf').mkdir()
        (self.prefix / 'conf/custom').write_text('keep')
        result = self.cli('uninstall')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.prefix / 'clash').exists())
        self.assertEqual((self.prefix / 'conf/custom').read_text(), 'keep')
        self.install()
        self.assertEqual((self.prefix / 'conf/custom').read_text(), 'keep')
        result = self.cli('uninstall', '--purge')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.prefix.exists())

    def test_purge_also_removes_owned_rollback_backup(self):
        archive, checksum = self.archive()
        result = self.cli('upgrade', '--archive', str(archive), '--sha256', checksum)
        self.assertEqual(result.returncode, 0, result.stderr)
        backup = self.prefix.with_name('.' + self.prefix.name + '.rust-previous')
        self.assertTrue(backup.exists())
        result = self.cli('uninstall', '--purge')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(backup.exists())

    def test_recover_restores_install_when_interrupted_between_directory_renames(self):
        backup = self.prefix.with_name('.' + self.prefix.name + '.rust-previous')
        stage = self.root / '.clash-rust-upgrade-interrupted'
        stage.mkdir()
        journal = self.prefix.with_name('.' + self.prefix.name + '.upgrade.json')
        journal.write_text(json.dumps({'format': 1, 'implementation': 'rust', 'root': str(self.prefix),
                                       'stage': str(stage), 'previous': str(backup), 'running': False}))
        self.prefix.rename(backup)
        result = subprocess.run([str(BINARY), '--root', str(self.prefix), 'recover'],
                                env=self.env, text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.prefix / 'clash').exists())
        self.assertFalse(journal.exists())
        self.assertEqual(self.cli('status').returncode, 0)


class InstallerPromptContract(unittest.TestCase):
    def run_prompt(self, answer=None, options=()):
        installer = Path(__file__).resolve().parents[2] / 'install.sh'
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory).resolve()
            pid, fd = pty.fork()
            if pid == 0:
                os.environ['HOME'] = str(home)
                command = 'cat "$1" | /bin/bash -s -- --archive "$2" --skip-core --no-shell "${@:3}"'
                os.execv('/bin/bash', ['/bin/bash', '-c', command, 'bash', str(installer),
                                      str(home / 'missing.tar.gz'), *options])
            output = b''
            sent = False
            deadline = time.monotonic() + 10
            try:
                while time.monotonic() < deadline:
                    if not select.select([fd], [], [], 0.1)[0]:
                        continue
                    try:
                        chunk = os.read(fd, 65536)
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                        break
                    if not chunk:
                        break
                    output += chunk
                    if answer is not None and not sent and '回车使用默认值'.encode() in output:
                        os.write(fd, (answer + '\n').encode())
                        sent = True
                else:
                    os.kill(pid, signal.SIGKILL)
                    self.fail('Installer prompt timed out')
            finally:
                os.close(fd)
                os.waitpid(pid, 0)
            return str(home), output.decode()

    def test_without_terminal_uses_default_without_reading_stdin(self):
        installer = Path(__file__).resolve().parents[2] / 'install.sh'
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory).resolve()
            result = subprocess.run(['/bin/bash', str(installer), '--archive', str(home / 'missing.tar.gz'),
                                     '--skip-core', '--no-shell'],
                                    env=dict(os.environ, HOME=str(home)), input='ignored path\n',
                                    text=True, capture_output=True, start_new_session=True, timeout=10)
            self.assertNotIn('回车使用默认值', result.stdout + result.stderr)
            self.assertIn(f'安装目录：{home}/.local/share/clash-linux-rust', result.stdout)

    def test_piped_installer_accepts_default(self):
        home, output = self.run_prompt('')
        self.assertIn(f'安装目录：{home}/.local/share/clash-linux-rust', output)

    def test_piped_installer_accepts_home_path_with_spaces(self):
        home, output = self.run_prompt('~/apps/clash with spaces')
        self.assertIn(f'安装目录：{home}/apps/clash with spaces', output)

    def test_explicit_prefix_and_yes_skip_prompt(self):
        for options in (('--prefix', '/tmp/clash custom'), ('--yes',)):
            home, output = self.run_prompt(options=options)
            self.assertNotIn('回车使用默认值', output)
            expected = '/tmp/clash custom' if options[0] == '--prefix' else home + '/.local/share/clash-linux-rust'
            self.assertIn('安装目录：' + expected, output)


if __name__ == '__main__':
    unittest.main(verbosity=2)
