"""Exercise transitions, API pagination and failure handling without clock waits."""
import importlib.util
from io import BytesIO
import json
import os
from pathlib import Path
import tempfile
import subprocess
import sys
import time
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

spec = importlib.util.spec_from_file_location('ci_watch', Path(__file__).resolve().parents[1] / 'ci_watch.py')
watcher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watcher)
SHA = 'a' * 40
BASE = 'b' * 40


class PullRequestCheck(unittest.TestCase):
    def test_pr_mode_rejects_watcher_state_and_notifications(self):
        command = [sys.executable, watcher.__file__, '--repo', 'owner/repo', '--sha', SHA, '--pr', '12']
        for flags in (['--resume'], ['--state', 'unused.json'], ['--notify'],
                      ['--session', 'unused'], ['--hennery', 'https://collector.example'],
                      ['--token-file', 'unused.token']):
            with self.subTest(flags=flags):
                result = subprocess.run(command + flags, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 2)
                self.assertIn('options require --run', result.stderr)

    def setUp(self):
        self.pr = {'id': 42, 'state': 'open', 'head': {'sha': SHA},
                   'base': {'sha': BASE, 'ref': 'main'}}
        self.latest = self.pr
        self.branch = {'object': {'sha': BASE}}
        self.run = {'id': 12, 'head_sha': SHA, 'event': 'pull_request', 'run_attempt': 2,
                    'status': 'completed', 'conclusion': 'success', 'pull_requests': [self.pr]}
        self.runs = [self.run]
        self.jobs = [{'id': 1, 'name': 'result', 'status': 'completed', 'conclusion': 'success'}]
        self.pr_reads = 0

    def request(self, repo, route):
        if route == 'pulls/7':
            self.pr_reads += 1
            return [self.pr if self.pr_reads == 1 else self.latest]
        if route == f'actions/workflows/ci.yml/runs?event=pull_request&head_sha={SHA}&per_page=100':
            return [{'workflow_runs': self.runs}]
        if route == 'actions/runs/12':
            return [self.run]
        if route == 'actions/runs/12/attempts/2/jobs?per_page=100':
            return [{'jobs': self.jobs}]
        self.assertEqual(route, 'git/ref/heads/main')
        return [self.branch]

    def check(self):
        self.pr_reads = 0
        return watcher.check_pr_ci('owner/repo', 7, SHA, self.request)

    def test_requires_the_current_aggregate_and_preserves_job_coverage(self):
        self.jobs.append({'id': 2, 'name': 'web', 'status': 'completed', 'conclusion': 'skipped'})
        report = self.check()
        self.assertEqual((report['outcome'], report['sha'], report['base_sha']), ('success', SHA, BASE))
        self.assertEqual(report['runs'][0]['jobs'][1]['conclusion'], 'skipped')
        self.jobs.pop(0)
        with self.assertRaisesRegex(watcher.WatchError, 'aggregate'):
            self.check()

    def test_new_attempt_pending_or_failed_does_not_inherit_older_success(self):
        self.runs.insert(0, self.run | {'id': 11})
        self.run.update(status='in_progress', conclusion=None)
        self.jobs.clear()
        self.assertEqual(self.check()['outcome'], 'pending')
        self.run.update(status='completed', conclusion='failure')
        self.assertEqual(self.check()['outcome'], 'failed')

    def test_does_not_borrow_evidence_from_push_or_another_pr(self):
        self.runs = [self.run | {'event': 'push'},
                     self.run | {'pull_requests': [self.pr | {'id': 43}]}]
        with self.assertRaisesRegex(watcher.WatchError, 'No core CI run'):
            self.check()
        self.runs = [self.run, self.run | {'id': 13, 'pull_requests': []}]
        with self.assertRaisesRegex(watcher.WatchError, 'does not identify this PR'):
            self.check()

    def test_refuses_a_run_for_an_earlier_base(self):
        self.run['pull_requests'] = [self.pr | {'base': {'ref': 'main', 'sha': 'c' * 40}}]
        with self.assertRaisesRegex(watcher.WatchError, 'different base'):
            self.check()

    def test_refuses_when_the_pr_head_or_target_branch_moves(self):
        self.latest = self.pr | {'head': {'sha': 'c' * 40}}
        with self.assertRaisesRegex(watcher.WatchError, 'changed while checking'):
            self.check()
        self.latest = self.pr
        self.branch = {'object': {'sha': 'c' * 40}}
        with self.assertRaisesRegex(watcher.WatchError, 'changed while checking'):
            self.check()


class Watch(unittest.TestCase):
    def test_gateway_error_retries_a_fresh_read(self):
        failures = [subprocess.CompletedProcess([], 1, '', f'gh: diagnostic (HTTP {status})\n')
                    for status in (502, 504)]
        success = subprocess.CompletedProcess([], 0, '[{"ok": true}]', '')
        with patch.object(watcher.subprocess, 'run', side_effect=[*failures, success]) as run, \
                patch.object(watcher.time, 'sleep') as sleep:
            self.assertEqual(watcher.api('owner/repo', 'actions/runs/12'), [{'ok': True}])
        self.assertEqual([call.args[0] for call in sleep.call_args_list], [1, 2])
        self.assertEqual(len({call.args[0][-1] for call in run.call_args_list}), 3)
        self.assertTrue(all(call.args[0][2:4] == ['--method', 'GET'] for call in run.call_args_list))

    def test_read_retry_cap_and_safe_diagnostics(self):
        for status, expected, kind in ((401, 1, 'authentication_required'), (403, 1, 'access_denied'),
                                       (429, 1, 'rate_limited'), (502, 3, 'service_unavailable')):
            with self.subTest(status=status):
                failure = subprocess.CompletedProcess([], 1, '', f'gh: private body (HTTP {status})\n')
                with patch.object(watcher.subprocess, 'run', return_value=failure) as run, \
                        patch.object(watcher.time, 'sleep'):
                    with self.assertRaises(watcher.GitHubReadError) as caught:
                        watcher.api('owner/repo', 'actions/runs/12')
                self.assertEqual(run.call_count, expected)
                self.assertEqual(caught.exception.kind, kind)
                self.assertNotIn('private body', str(caught.exception))

    def test_api_observes_new_status_despite_a_response_cache(self):
        for route in ('actions/runs/12', 'actions/runs/12/attempts/2/jobs?per_page=100'):
            with self.subTest(route=route):
                cache = {}
                current = {'status': 'queued'}
                def transport(command, **kwargs):
                    endpoint = command[-1]
                    parsed = urlsplit(endpoint)
                    self.assertEqual(parsed.path, 'repos/owner/repo/' + route.split('?')[0])
                    if '?' in route:
                        self.assertEqual(parse_qs(parsed.query)['per_page'], ['100'])
                    raw = cache.setdefault(endpoint, json.dumps([dict(current)]))
                    return subprocess.CompletedProcess(command, 0, raw, '')
                with patch.object(watcher.subprocess, 'run', side_effect=transport):
                    self.assertEqual(watcher.api('owner/repo', route)[0]['status'], 'queued')
                    current['status'] = 'completed'
                    self.assertEqual(watcher.api('owner/repo', route)[0]['status'], 'completed')

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.state = Path(self.temp.name) / 'nested/state.json'
        self.clock = 0
        self.events = []
        self.routes = []
        self.iteration = 0

    def request(self, repo, route):
        self.routes.append(route)
        if route == 'actions/runs/12':
            self.iteration += 1
            done = self.iteration >= 4
            return [{'id': 12, 'head_sha': SHA, 'run_attempt': 2,
                     'status': 'completed' if done else 'in_progress',
                     'conclusion': 'success' if done else None}]
        self.assertEqual(route, 'actions/runs/12/attempts/2/jobs?per_page=100')
        return [{'jobs': [{'id': 1, 'name': 'Rust', 'status': 'completed', 'conclusion': 'success'}]},
                {'jobs': [{'id': 2, 'name': 'Nix', 'status': 'in_progress', 'conclusion': None}]}]

    def sleep(self, seconds):
        self.clock += seconds

    def run_watch(self, request=None, **kwargs):
        return watcher.watch('owner/repo', SHA, [12], self.state, interval=10,
                             request=request or self.request, now=lambda: self.clock,
                             sleep=self.sleep, emit=self.events.append, **kwargs)

    def test_unchanged_polls_are_silent_and_success_is_saved(self):
        self.assertEqual(self.run_watch(), 0)
        self.assertEqual(self.iteration, 4)
        self.assertEqual(len(self.events), 2)
        state = json.loads(self.state.read_text())
        self.assertEqual(state['outcome'], 'success')
        self.assertEqual(len(state['runs'][0]['jobs']), 2)
        self.assertEqual(list(self.state.parent.iterdir()), [self.state])

    def test_cancelled_run_is_not_success(self):
        def request(repo, route):
            pages = self.request(repo, route)
            if route == 'actions/runs/12':
                pages[0].update(status='completed', conclusion='cancelled')
            return pages
        self.assertEqual(self.run_watch(request), 1)

    def test_failed_job_returns_before_other_jobs_finish(self):
        def request(repo, route):
            pages = self.request(repo, route)
            if '/jobs?' in route:
                pages[1]['jobs'][0].update(status='completed', conclusion='failure')
            return pages
        self.assertEqual(self.run_watch(request), 1)
        self.assertEqual(self.iteration, 1)

    def test_wrong_source_never_becomes_success(self):
        def request(repo, route):
            pages = self.request(repo, route)
            pages[0]['head_sha'] = 'b' * 40
            return pages
        self.assertEqual(self.run_watch(request), 2)
        self.assertEqual(json.loads(self.state.read_text())['outcome'], 'api_error')

    def test_transient_api_failure_recovers(self):
        def request(repo, route):
            if self.clock == 0:
                raise watcher.WatchError('temporary')
            return self.request(repo, route)
        self.assertEqual(self.run_watch(request), 0)
        self.assertEqual(json.loads(self.events[0])['outcome'], 'api_error')

    def test_stale_age_uses_the_most_recent_success_even_if_the_snapshot_was_unchanged(self):
        checkpoint = {'started': 0, 'changed': 0, 'snapshot': None}
        def interrupt_after_two_polls(repo, route):
            if self.clock == 20:
                raise InterruptedErrorByTest()
            return self.request(repo, route)

        class InterruptedErrorByTest(Exception):
            pass

        with self.assertRaises(InterruptedErrorByTest):
            self.run_watch(interrupt_after_two_polls, checkpoint=checkpoint,
                           wall_now=lambda: 100 + self.clock)
        self.assertEqual(len(self.events), 1)
        saved = json.loads(self.state.read_text())['_watch']
        self.clock = 30

        def unauthenticated(*_):
            raise watcher.GitHubReadError(401)

        self.assertEqual(self.run_watch(unauthenticated, checkpoint=saved,
                                        wall_now=lambda: 100 + self.clock), 2)
        event = json.loads(self.state.read_text())
        self.assertEqual(event['last_success_at'], '1970-01-01T00:01:50+00:00')
        self.assertEqual(event['last_success_age_seconds'], 20)
        self.assertEqual(event['consecutive_errors'], 1)
        self.assertEqual(event['http_status'], 401)
        self.assertEqual(event['error_kind'], 'authentication_required')

    def test_stalled_job_wakes_the_caller_with_its_actual_state(self):
        self.assertEqual(self.run_watch(stall_after=15), 3)
        state = json.loads(self.state.read_text())
        self.assertEqual(state['outcome'], 'stalled')
        self.assertEqual(state['runs'][0]['id'], 12)

    def test_deadline_is_not_reset_by_status_changes(self):
        self.assertEqual(self.run_watch(timeout=15), 3)
        self.assertEqual(self.clock, 15)
        self.assertEqual(json.loads(self.state.read_text())['outcome'], 'timeout')

    def test_cli_reads_gh_pages_and_invokes_callback_once(self):
        root = Path(self.temp.name)
        gh = root / 'gh'
        gh.write_text('#!' + sys.executable + '\n' + '''import json, sys
if '/jobs?' in sys.argv[-1]:
    print(json.dumps([{'jobs': []}]))
else:
    print(json.dumps([{'id': 12, 'head_sha': 'a' * 40, 'run_attempt': 1,
                      'status': 'completed', 'conclusion': 'success'}]))
''')
        gh.chmod(0o700)
        callback = root / 'callback.py'
        callback.write_text('import json, pathlib, sys\n'
                            'assert json.loads(pathlib.Path(sys.argv[2]).read_text())["outcome"] == "success"\n'
                            'with pathlib.Path(sys.argv[1]).open("a") as f: f.write("called\\n")\n')
        called = root / 'called'
        result = subprocess.run([sys.executable, str(Path(watcher.__file__)), '--repo', 'owner/repo',
                                 '--sha', SHA, '--run', '12', '--state', str(self.state), '--notify',
                                 sys.executable, str(callback), str(called)],
                                env=dict(os.environ, PATH=str(root) + os.pathsep + os.environ['PATH']),
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(called.read_text(), 'called\n')

    def test_supervisor_restart_resumes_pending_watch_and_retries_only_notification(self):
        root = Path(self.temp.name)
        finished = root / 'finished'
        queries = root / 'queries'
        gh = root / 'gh'
        gh.write_text('#!' + sys.executable + '\n' + '''
import json, os, pathlib, sys
with pathlib.Path(os.environ['FAKE_QUERIES']).open('a') as log:
    log.write('query\\n')
done = pathlib.Path(os.environ['FAKE_FINISHED']).exists()
if '/jobs?' in sys.argv[-1]:
    print(json.dumps([{'jobs': []}]))
else:
    print(json.dumps([{'id': 12, 'head_sha': 'a' * 40, 'run_attempt': 1,
                      'status': 'completed' if done else 'in_progress',
                      'conclusion': 'success' if done else None}]))
''')
        gh.chmod(0o700)
        callback = root / 'callback.py'
        callback.write_text('''
import json, pathlib, sys
state = json.loads(pathlib.Path(sys.argv[2]).read_text())
assert state['outcome'] == 'success'
receipt = pathlib.Path(sys.argv[1])
key = state['_watch']['request_key']
if not receipt.exists():
    receipt.write_text(key)
    sys.exit(1)  # Downstream accepted the key, then the acknowledgement was lost.
assert receipt.read_text() == key
''')
        receipt = root / 'receipt'
        command = [sys.executable, watcher.__file__, '--repo', 'owner/repo', '--sha', SHA,
                   '--run', '12', '--state', str(self.state), '--interval', '30',
                   '--resume', '--notify', sys.executable, str(callback), str(receipt)]
        env = dict(os.environ, PATH=str(root) + os.pathsep + os.environ['PATH'],
                   FAKE_FINISHED=str(finished), FAKE_QUERIES=str(queries))

        def run(argv=command):
            return subprocess.run(argv, env=env, capture_output=True, text=True, timeout=10)

        with subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL) as initiated:
            try:
                deadline = time.monotonic() + 10
                while True:
                    if self.state.exists():
                        pending = json.loads(self.state.read_text())
                        if pending['_watch']['snapshot'] is not None:
                            break
                    self.assertIsNone(initiated.poll())
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                self.assertEqual(pending['outcome'], 'pending')
                self.assertEqual(run().returncode, 5)  # A second supervisor cannot poll or send.
            finally:
                initiated.kill()
                initiated.wait(timeout=10)

        finished.touch()
        self.assertEqual(run().returncode, 4)
        terminal = json.loads(self.state.read_text())
        self.assertEqual(terminal['outcome'], 'success')
        self.assertEqual(terminal['_watch']['started'], pending['_watch']['started'])
        self.assertEqual(terminal['_watch']['notification'], 'pending')
        calls = queries.read_text()
        different_run = command.copy()
        different_run[command.index('--run') + 1] = '13'
        self.assertEqual(run(different_run).returncode, 5)
        self.assertEqual(run([arg for arg in command if arg != '--resume']).returncode, 5)
        self.assertEqual(run().returncode, 0)
        self.assertEqual(json.loads(self.state.read_text())['_watch']['notification'], 'accepted')
        receipt.unlink()
        self.assertEqual(run().returncode, 0)
        self.assertFalse(receipt.exists())
        self.assertEqual(queries.read_text(), calls)

    def test_restart_keeps_original_deadline(self):
        checkpoint = {'started': 0, 'changed': 0, 'snapshot': None}
        self.clock = 30
        self.assertEqual(self.run_watch(timeout=15, checkpoint=checkpoint), 3)
        self.assertEqual(self.routes, [])
        self.assertEqual(json.loads(self.state.read_text())['outcome'], 'timeout')

    def test_hennery_wake_requires_scoped_receipt_and_keeps_stable_request(self):
        token = Path(self.temp.name) / 'token'
        token.write_text('test-bearer')
        checkpoint = {'request_key': 'ci-watch-stable',
                      'snapshot': {'outcome': 'success'},
                      'config': {'repo': 'owner/repo', 'sha': SHA, 'run_ids': [12]}}
        data = {'session_id': 'parked', 'operation_id': 'operation-1', 'state': 'queued'}
        requests = []

        def open_request(request, timeout):
            self.assertEqual(request.full_url, 'https://collector.example/mcp/external/hennery')
            self.assertEqual(request.get_header('Authorization'), 'Bearer test-bearer')
            payload = json.loads(request.data)
            requests.append(payload)
            self.assertEqual(payload['params']['name'], 'session_prompt')
            args = payload['params']['arguments']
            self.assertEqual((args['delivery'], args['request_key'], args['session_id']),
                             ('queue', 'ci-watch-stable', 'parked'))
            return BytesIO(json.dumps({'id': payload['id'], 'result': {
                'structuredContent': {'data': data}, 'isError': False}}).encode())

        with patch.object(watcher.urllib.request, 'build_opener') as opener:
            opener.return_value.open.side_effect = open_request
            for refusal in ({'state': 'failed'}, {'session_id': 'elsewhere'}):
                original = data.copy()
                data.update(refusal)
                with self.assertRaises(watcher.WatchError):
                    watcher.wake_hennery('https://collector.example', 'parked', token, checkpoint)
                data = original
            self.assertEqual(watcher.wake_hennery('https://collector.example', 'parked', token,
                                                 checkpoint), 'operation-1')
        self.assertEqual(requests[0], requests[1])
        self.assertEqual(requests[0], requests[2])
