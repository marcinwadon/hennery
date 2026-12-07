#!/usr/bin/env python3
"""Verify the agreed PRs and qualification of one exact release candidate."""
import argparse
import os
from pathlib import Path
import re
import socket
import subprocess

import core_ci
import gate
import qualified_main
import tag_signature


GPG = Path(__file__).resolve().with_name('gpg-no-pinentry.sh')


def is_ancestor(ancestor, descendant):
    result = subprocess.run(['git', 'merge-base', '--is-ancestor', ancestor, descendant])
    gate.require(result.returncode in (0, 1),
                 'cannot verify git ancestry; fetch origin main in a full checkout')
    return result.returncode == 0


def valid_sha(value):
    return isinstance(value, str) and re.fullmatch(r'[0-9a-f]{40}', value) is not None


def check(api, source, required_prs):
    gate.require(valid_sha(source), '--source must be a full lowercase Git commit SHA')
    main = qualified_main.fresh(api, '/git/ref/heads/main')['object']['sha']
    gate.require(valid_sha(main) and is_ancestor(source, main),
                 'release candidate is not on GitHub main')

    merged = {}
    for number in sorted(set(required_prs)):
        pr = qualified_main.fresh(api, f'/pulls/{number}')
        base = pr['base']
        gate.require(pr['merged'] is True and base['ref'] == 'main'
                     and base['repo']['full_name'] == gate.REPOSITORY,
                     f'PR #{number} must be merged into {gate.REPOSITORY}:main')
        commit = pr.get('merge_commit_sha')
        gate.require(valid_sha(commit) and is_ancestor(commit, source),
                     f'PR #{number} merge commit is missing from candidate {source}')
        merged[str(number)] = commit

    ci = core_ci.successful_run(core_ci.main_runs(api, source))
    gate.require(ci is not None, 'successful core CI is required for the exact candidate')
    packaging = qualified_main.select(api, source)
    return {'source_sha': source, 'required_pr_merge_commits': merged,
            'core_ci_run_id': ci['id'], 'packaging_run_id': packaging['run_id']}


def sign_personal_tag(tag, source):
    fingerprint = tag_signature.PERSONAL_FINGERPRINT
    host = socket.gethostname()
    listing = subprocess.run(
        [GPG, '--with-colons', '--with-fingerprint', '--list-secret-keys', fingerprint],
        capture_output=True, text=True,
    )
    records = [line.split(':') for line in listing.stdout.splitlines()]
    # GnuPG field 15 is '+' for local secret material, '#' for a stub,
    # and a serial number for a token. The next fpr record identifies the key.
    local = any(
        len(key) > 14 and key[0] == 'sec' and key[14] == '+'
        and len(fpr) > 9 and fpr[0] == 'fpr' and fpr[9] == fingerprint
        for key, fpr in zip(records, records[1:])
    )
    gate.require(listing.returncode == 0 and local,
                 f'{host}: Personal software signing key {fingerprint} is unavailable locally. '
                 'Run on the Personal host in the configured GnuPG home.')
    result = subprocess.run(
        ['git', '-c', 'gpg.format=openpgp', '-c', f'gpg.openpgp.program={GPG}',
         'tag', '-u', fingerprint + '!', '-m', f'Release {tag}', tag, source],
        stdin=subprocess.DEVNULL,
    )
    gate.require(result.returncode == 0,
                 f'{host}: could not create {tag} with Personal signer {fingerprint}. '
                 'Check the Git/GnuPG error above. If the software key is locked, '
                 'the maintainer must unlock it on Personal before retrying.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', required=True, help='full commit SHA to tag')
    scope = parser.add_mutually_exclusive_group(required=True)
    scope.add_argument('--require-pr', type=int, action='append', metavar='NUMBER',
                       help='required same-repository PR; repeat for each agreed PR')
    scope.add_argument('--no-required-prs', action='store_true',
                       help='confirm that the agreed release scope has no required PRs')
    parser.add_argument('--sign-personal-tag', metavar='TAG',
                        help='after qualification, create a local tag with the Personal software key')
    args = parser.parse_args()
    required_prs = args.require_pr or []
    if any(number < 1 for number in required_prs):
        parser.error('--require-pr expects positive PR numbers')
    if args.sign_personal_tag is not None and not re.fullmatch(tag_signature.TAG_PATTERN, args.sign_personal_tag):
        parser.error('--sign-personal-tag expects a release tag, such as v1.2.3')
    token = os.environ.get('GH_TOKEN')
    if not token:
        parser.error('set GH_TOKEN to a token with read access to GitHub PRs and Actions')
    try:
        receipt = check(gate.GitHub(token), args.source, required_prs)
        if args.sign_personal_tag:
            sign_personal_tag(args.sign_personal_tag, args.source)
            receipt.update(tag=args.sign_personal_tag,
                           signing_host=socket.gethostname(),
                           signing_fingerprint=tag_signature.PERSONAL_FINGERPRINT)
    except (gate.Refused, KeyError, TypeError, OSError) as error:
        parser.exit(1, f'FAIL: release preflight: {error}\n')
    print(gate.canonical(receipt).decode(), end='')


if __name__ == '__main__':
    main()
