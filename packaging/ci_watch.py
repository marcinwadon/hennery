#!/usr/bin/env python3
"""Watch exact Actions runs without a model; emit changes and an actionable result."""
import argparse
from contextlib import contextmanager
import datetime
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


class WatchError(Exception):
    pass


GITHUB_RETRYABLE = {502, 503, 504}


class GitHubReadError(WatchError):
    def __init__(self, status):
        self.status = status
        self.kind, message = {
            401: ('authentication_required', 'GitHub authentication is required'),
            403: ('access_denied', 'GitHub denied the request; check permissions or rate limits'),
            429: ('rate_limited', 'GitHub rate limited the request; wait before resuming'),
        }.get(status, ('service_unavailable', 'GitHub is temporarily unavailable')
              if status in GITHUB_RETRYABLE else ('github_request_failed', 'GitHub API request failed'))
        super().__init__(f'{message} (HTTP {status})' if status else message)


def api(repo, route):
    # Retry only read requests with a gateway/service failure. Each attempt
    # gets a fresh nonce in case an intermediary cached the previous response.
    deadline = time.monotonic() + 30
    for delay in (1, 2, None):
        nonce = ('&' if '?' in route else '?') + '_=' + uuid.uuid4().hex
        result = subprocess.run(
            ['gh', 'api', '--method', 'GET', '--paginate', '--slurp', f'repos/{repo}/{route}{nonce}'],
            capture_output=True, text=True, timeout=max(0.001, deadline - time.monotonic()),
        )
        if not result.returncode:
            try:
                return json.loads(result.stdout)
            except ValueError as error:
                raise WatchError('GitHub returned invalid JSON') from error
        # Retain only the numeric status from gh's diagnostic. Remote text may
        # contain secrets or data that should never be published in a report.
        match = re.search(r'^gh: [^\n]*\(HTTP ([1-5][0-9]{2})\)\s*\Z', result.stderr, re.MULTILINE)
        status = int(match[1]) if match else None
        if status not in GITHUB_RETRYABLE or delay is None or time.monotonic() + delay >= deadline:
            raise GitHubReadError(status)
        time.sleep(delay)


def snapshot(repo, sha, run_ids, request=api):
    runs = []
    for run_id in run_ids:
        pages = request(repo, f'actions/runs/{run_id}')
        if len(pages) != 1:
            raise WatchError('Expected one workflow run')
        run = pages[0]
        if run.get('id') != run_id or run.get('head_sha') != sha:
            raise WatchError(f'Run {run_id} does not match the requested source')
        attempt = run.get('run_attempt')
        if not isinstance(attempt, int) or attempt < 1:
            raise WatchError('Workflow run has no valid attempt')
        pages = request(repo, f'actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100')
        jobs = []
        for page in pages:
            jobs.extend({key: job.get(key) for key in ('id', 'name', 'status', 'conclusion')}
                        for job in page['jobs'])
        runs.append({key: run.get(key) for key in ('id', 'name', 'status', 'conclusion', 'run_attempt')}
                    | {'jobs': sorted(jobs, key=lambda job: job['id'])})
    failed = any(
        run['status'] == 'completed' and run['conclusion'] != 'success'
        or any(job['status'] == 'completed' and job['conclusion'] not in ('success', 'skipped')
               for job in run['jobs'])
        for run in runs
    )
    complete = all(run['status'] == 'completed' and run['conclusion'] == 'success' for run in runs)
    return {'repo': repo, 'sha': sha, 'runs': runs,
            'outcome': 'failed' if failed else 'success' if complete else 'pending'}


def check_pr_ci(repo, number, sha, request=api):
    """Verify Hennery's aggregate core CI for the current PR head and base."""
    (pr,) = request(repo, f'pulls/{number}')
    if pr['state'] != 'open' or pr['head']['sha'] != sha:
        raise WatchError('Open PR does not match the requested head')
    base = pr['base']
    pages = request(repo, f'actions/workflows/ci.yml/runs?event=pull_request&head_sha={sha}&per_page=100')
    runs = [run for page in pages for run in page['workflow_runs']
            if run['event'] == 'pull_request' and run['head_sha'] == sha
            and (not run['pull_requests'] or any(ref['id'] == pr['id'] for ref in run['pull_requests']))]
    if not runs:
        raise WatchError('No core CI run identifies this PR and head')
    newest = max(runs, key=lambda run: run['id'])
    refs = [ref for ref in newest['pull_requests'] if ref['id'] == pr['id'] and ref['head']['sha'] == sha]
    if not refs:
        raise WatchError('Latest core CI run does not identify this PR and head')
    if not any(ref['base']['ref'] == base['ref'] and ref['base']['sha'] == base['sha'] for ref in refs):
        raise WatchError('Core CI run was recorded against a different base')
    current = snapshot(repo, sha, [newest['id']], request)
    result = [job for job in current['runs'][0]['jobs'] if job['name'] == 'result']
    if current['outcome'] == 'success' and (len(result) != 1
            or result[0]['status'] != 'completed' or result[0]['conclusion'] != 'success'):
        raise WatchError('Core CI has no successful aggregate result job')
    # A branch may move while the run and its jobs are being read. Check the
    # target branch directly as well as rereading the PR before issuing evidence.
    (latest,) = request(repo, f'pulls/{number}')
    (branch,) = request(repo, 'git/ref/heads/' + base['ref'])
    if (latest['state'] != 'open' or latest['head']['sha'] != sha
            or latest['base']['ref'] != base['ref'] or latest['base']['sha'] != base['sha']
            or branch['object']['sha'] != base['sha']):
        raise WatchError('PR head or base changed while checking core CI')
    return current | {'pr': number, 'base_ref': base['ref'], 'base_sha': base['sha']}


def write_state(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=path.name + '.', dir=path.parent)
    try:
        with os.fdopen(fd, 'w') as stream:
            json.dump(value, stream, sort_keys=True)
            stream.write('\n')
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def watch(repo, sha, run_ids, state, interval=30, timeout=7200, stall_after=1800,
          request=api, now=time.monotonic, sleep=time.sleep, emit=print, checkpoint=None,
          wall_now=time.time):
    started = checkpoint['started'] if checkpoint else now()
    changed = checkpoint['changed'] if checkpoint else started
    previous = checkpoint['snapshot'] if checkpoint else None
    last_success = checkpoint.get('last_success') if checkpoint else None
    failures = (previous or {}).get('consecutive_errors', 0)
    while True:
        read_error = None
        if now() - started >= timeout:
            current = {'repo': repo, 'sha': sha, 'outcome': 'timeout', 'runs': list(run_ids)}
        else:
            try:
                current = snapshot(repo, sha, run_ids, request)
                last_success = wall_now()
                failures = 0
            except (WatchError, OSError, subprocess.TimeoutExpired, ValueError, KeyError, TypeError) as error:
                read_error = error
                failures += 1
                current = {'repo': repo, 'sha': sha, 'outcome': 'api_error',
                           'runs': list(run_ids), 'consecutive_errors': failures}
                if isinstance(error, GitHubReadError):
                    current |= {'error_kind': error.kind, 'http_status': error.status}
                if last_success is not None:
                    current |= {'last_success_at': timestamp(last_success),
                                'last_success_age_seconds': max(0, int(wall_now() - last_success))}
        updated = current != previous
        if updated:
            changed = now()
            previous = current
        outcome = current['outcome']
        code = {'success': 0, 'failed': 1, 'timeout': 3}.get(outcome)
        if outcome == 'api_error' and (failures >= 3 or isinstance(read_error, GitHubReadError)
                                       and read_error.status in (401, 403, 429)):
            code = 2
        if outcome == 'pending' and now() - changed >= stall_after:
            current = current | {'outcome': 'stalled'}
            code = 3
        report = updated or code is not None
        if report or checkpoint is not None and outcome == 'pending':
            event = current | {'observed_at': timestamp(wall_now())}
            if checkpoint is not None:
                checkpoint.update(changed=changed, snapshot=current, exit_code=code, last_success=last_success)
                event['_watch'] = checkpoint
            write_state(state, event)
        if report:
            emit(json.dumps(current | {'observed_at': event['observed_at']}, sort_keys=True))
        if code is not None:
            return code
        remaining = timeout - (now() - started)
        if outcome == 'pending':
            remaining = min(remaining, stall_after - (now() - changed))
        sleep(min(interval, max(0, remaining)))


def timestamp(seconds):
    return datetime.datetime.fromtimestamp(seconds, datetime.timezone.utc).isoformat()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def wake_hennery(origin, session, token_file, checkpoint):
    snapshot = checkpoint['snapshot']
    repo, sha = checkpoint['config']['repo'], checkpoint['config']['sha']
    runs = ', '.join(f'https://github.com/{repo}/actions/runs/{run}'
                     for run in checkpoint['config']['run_ids'])
    text = (f'CI watch for {repo} at {sha} ended with {snapshot["outcome"]}. '
            f'Runs: {runs}. Recheck GitHub and continue the existing task as authorized.')
    request_key = checkpoint['request_key']
    payload = {'jsonrpc': '2.0', 'id': request_key, 'method': 'tools/call',
               'params': {'name': 'session_prompt', 'arguments': {
                   'request_key': request_key, 'session_id': session, 'text': text, 'delivery': 'queue'}}}
    try:
        token = token_file.read_text().strip()
        if not token or not token.isascii() or any(char.isspace() for char in token):
            raise WatchError('Invalid Hennery credential file')
        request = urllib.request.Request(origin + '/mcp/external/hennery',
                                         data=json.dumps(payload).encode(),
                                         headers={'Authorization': 'Bearer ' + token,
                                                  'Content-Type': 'application/json',
                                                  'Accept': 'application/json, text/event-stream',
                                                  'MCP-Protocol-Version': '2025-11-25'})
        with urllib.request.build_opener(NoRedirect()).open(request, timeout=30) as response:
            body = json.loads(response.read(65536))
    except urllib.error.HTTPError as error:
        raise WatchError(f'Hennery returned HTTP {error.code}') from None
    except (OSError, ValueError):
        raise WatchError('Hennery notification request failed') from None
    try:
        result = body['result']
        receipt = result['structuredContent']['data']
        operation_id = receipt['operation_id']
        if (body['id'] == request_key and result['isError'] is False
                and receipt['session_id'] == session
                and isinstance(operation_id, str) and operation_id
                and receipt['state'] in ('queued', 'running', 'completed')):
            return operation_id
    except (KeyError, TypeError):
        pass
    raise WatchError('Hennery did not confirm durable acceptance of the notification')


def notify(callback, state):
    try:
        if subprocess.run([*callback, str(state.resolve())], timeout=30).returncode:
            raise WatchError('Notification callback failed')
    except (OSError, subprocess.TimeoutExpired):
        raise WatchError('Notification callback failed') from None


@contextmanager
def watch_lock(state, resume):
    # Keep one writer and one callback in flight, even when two supervisors
    # are accidentally started against the same state file.
    try:
        import fcntl
    except ImportError:
        if resume:
            raise WatchError('Supervised watching requires Unix') from None
        yield
        return
    state.parent.mkdir(parents=True, exist_ok=True)
    with state.with_suffix(state.suffix + '.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise WatchError('Watch state is already in use') from None
        yield


def resume_watch(args, run_ids, state):
    config = {'repo': args.repo, 'sha': args.sha, 'run_ids': run_ids, 'timeout': args.timeout,
              'stall_after': args.stall_after, 'callback': args.notify,
              'hennery': args.hennery, 'session': args.session,
              'token_file': str(args.token_file.resolve()) if args.token_file else None}
    try:
        event = json.loads(state.read_text())
    except FileNotFoundError:
        started = time.time()
        checkpoint = {'config': config, 'request_key': 'ci-watch-' + uuid.uuid4().hex,
                      'started': started, 'changed': started, 'snapshot': None, 'exit_code': None,
                      'notification': 'pending' if args.notify or args.hennery else 'disabled'}
        write_state(state, {'repo': args.repo, 'sha': args.sha, 'runs': run_ids,
                            'outcome': 'pending', '_watch': checkpoint})
    else:
        checkpoint = event.get('_watch')
        if not checkpoint or checkpoint.get('config') != config:
            raise WatchError('State belongs to a different watch; choose a fresh state path')
    code = checkpoint['exit_code']
    if code is None:
        code = watch(args.repo, args.sha, run_ids, state, args.interval, args.timeout,
                     args.stall_after, now=time.time, checkpoint=checkpoint)
    if checkpoint['notification'] == 'pending':
        event = json.loads(state.read_text())
        try:
            if args.hennery:
                checkpoint['operation_id'] = wake_hennery(args.hennery, args.session,
                                                          args.token_file, checkpoint)
            else:
                notify(args.notify, state)
        except WatchError as error:
            print(str(error), file=sys.stderr)
            return 4
        checkpoint['notification'] = 'accepted'
        write_state(state, event | {'_watch': checkpoint})
    return code


def foreground_watch(args, run_ids, state):
    try:
        event = json.loads(state.read_text())
    except (FileNotFoundError, ValueError):
        pass
    else:
        if isinstance(event, dict) and '_watch' in event:
            raise WatchError('State belongs to a supervised watch; use --resume or a fresh state path')
    code = watch(args.repo, args.sha, run_ids, state, args.interval, args.timeout, args.stall_after)
    if args.notify:
        try:
            notify(args.notify, state)
        except WatchError as error:
            print(str(error), file=sys.stderr)
            return 4
    return code


def positive(value):
    number = float(value)
    if not math.isfinite(number) or number <= 0:
        raise argparse.ArgumentTypeError('must be a finite positive number')
    return number


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', required=True)
    parser.add_argument('--sha', required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--run', type=int, action='append')
    mode.add_argument('--pr', type=int, help='verify the current Hennery PR core CI once')
    parser.add_argument('--state', type=Path)
    parser.add_argument('--interval', type=positive, default=30)
    parser.add_argument('--timeout', type=positive, default=7200)
    parser.add_argument('--stall-after', type=positive, default=1800)
    parser.add_argument('--resume', action='store_true',
                        help='resume a supervised watch and retry any unaccepted terminal notification')
    parser.add_argument('--hennery', help='HTTPS origin of an authorized Hennery collector (requires --resume)')
    parser.add_argument('--session', help='owning Hennery session to wake')
    parser.add_argument('--token-file', type=Path, help='file containing a scoped Hennery bearer credential')
    parser.add_argument('--notify', nargs=argparse.REMAINDER,
                        help='local callback argv, invoked once on exit with the state path appended')
    args = parser.parse_args()
    if not re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', args.repo):
        parser.error('repo must be owner/name')
    if not re.fullmatch(r'[0-9a-f]{40}', args.sha):
        parser.error('supply a full source SHA')
    if args.pr is not None:
        if args.pr < 1:
            parser.error('supply a positive PR number')
        if args.notify is not None or any((args.state, args.resume, args.hennery,
                                            args.session, args.token_file)):
            parser.error('state, resume and notification options require --run')
        try:
            result = check_pr_ci(args.repo, args.pr, args.sha)
        except (WatchError, OSError, subprocess.TimeoutExpired, ValueError, KeyError, TypeError) as error:
            print(str(error) if isinstance(error, WatchError) else 'Could not verify core CI', file=sys.stderr)
            return 2
        print(json.dumps(result, sort_keys=True))
        return {'success': 0, 'failed': 1, 'pending': 3}[result['outcome']]
    if not args.state or any(run < 1 for run in args.run):
        parser.error('watching runs requires --state and positive run IDs')
    if any((args.hennery, args.session, args.token_file)):
        if not all((args.resume, args.hennery, args.session, args.token_file)) or args.notify is not None:
            parser.error('supply --resume, --hennery, --session and --token-file together, without --notify')
        origin = urllib.parse.urlsplit(args.hennery)
        if (origin.scheme != 'https' or not origin.hostname or origin.username is not None
                or origin.path not in ('', '/') or origin.query or origin.fragment):
            parser.error('--hennery must be an HTTPS origin')
        args.hennery = args.hennery.rstrip('/')
    if args.notify is not None and not args.notify:
        parser.error('--notify requires an executable')
    run_ids = sorted(set(args.run))
    state = args.state.resolve()
    try:
        with watch_lock(state, args.resume):
            if args.resume:
                return resume_watch(args, run_ids, state)
            return foreground_watch(args, run_ids, state)
    except WatchError as error:
        print(str(error), file=sys.stderr)
        return 5
    except (ValueError, KeyError, TypeError, AttributeError):
        print('Invalid watch configuration or checkpoint', file=sys.stderr)
        return 5


if __name__ == '__main__':
    sys.exit(main())
