from contextlib import chdir
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import gate
import pre_tag
import qualified_main
import tag_signature


class PreTag(unittest.TestCase):
    def setUp(self):
        repository = tempfile.TemporaryDirectory()
        self.addCleanup(repository.cleanup)
        self.enterContext(chdir(repository.name))
        self.git = ['git', '-c', 'commit.gpgsign=false',
                    '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid']
        self.run_git('init', '--template=')
        self.initial = self.commit('initial')
        self.merged = self.commit('merge fixture')
        self.source = self.commit('release candidate')
        self.main = self.commit('newer merge')
        self.run_git('checkout', '--detach', self.initial)
        self.unmerged = self.commit('PR branch')
        self.packaging_run = {
            'id': 42, 'workflow_id': 9, 'path': '.github/workflows/packaging.yml',
            'head_sha': self.source, 'head_branch': 'main', 'event': 'push',
            'repository': {'full_name': gate.REPOSITORY}, 'status': 'completed',
            'conclusion': 'success', 'run_attempt': 1}
        self.artifacts = [
            {'id': index, 'name': name, 'digest': 'sha256:' + 'c' * 64, 'expired': False,
             'workflow_run': {'head_sha': self.source}}
            for index, name in enumerate(['release-payload-42', *qualified_main.PROOFS], 1)]
        self.core_run = self.packaging_run | {'id': 100}
        self.pr = {'merged': True, 'merge_commit_sha': self.merged,
                   'base': {'ref': 'main', 'repo': {'full_name': gate.REPOSITORY}}}
        self.later_pr = self.pr | {'merge_commit_sha': self.main}
        self.api = Mock()
        self.api.get.side_effect = self.get
        self.api.pages.return_value = self.artifacts

    def run_git(self, *args):
        return subprocess.check_output(self.git + list(args), text=True, stderr=subprocess.PIPE).strip()

    def commit(self, message):
        self.run_git('commit', '--allow-empty', '-m', message)
        return self.run_git('rev-parse', 'HEAD')

    def get(self, suffix):
        path = suffix.split('?', 1)[0]
        return {
            '/git/ref/heads/main': {'object': {'sha': self.main}},
            '/pulls/12': self.pr,
            '/pulls/13': self.later_pr,
            '/actions/workflows/ci.yml/runs': {'workflow_runs': [self.core_run]},
            '/actions/workflows/packaging.yml': {'id': 9},
            '/actions/workflows/packaging.yml/runs': {'workflow_runs': [self.packaging_run]},
        }[path]

    def test_receipt_binds_agreed_pr_and_both_runs_to_candidate(self):
        self.assertEqual(pre_tag.check(self.api, self.source, [12]), {
            'source_sha': self.source, 'required_pr_merge_commits': {'12': self.merged},
            'core_ci_run_id': 100, 'packaging_run_id': 42})

    def test_candidate_cannot_be_a_branch_tip_outside_main(self):
        with self.assertRaisesRegex(gate.Refused, 'candidate is not on GitHub main'):
            pre_tag.check(self.api, self.unmerged, [12])

    def test_open_pr_is_refused_even_when_platform_supplies_a_merge_sha(self):
        self.pr['merged'] = False
        with self.assertRaisesRegex(gate.Refused, 'PR #12 must be merged'):
            pre_tag.check(self.api, self.source, [12])

    def test_pr_merged_after_candidate_or_off_main_is_refused(self):
        with self.assertRaisesRegex(gate.Refused, 'PR #13 merge commit is missing'):
            pre_tag.check(self.api, self.source, [12, 13])
        self.pr['merge_commit_sha'] = self.unmerged
        with self.assertRaisesRegex(gate.Refused, 'PR #12 merge commit is missing'):
            pre_tag.check(self.api, self.source, [12])
        self.pr['base']['ref'] = 'other'
        with self.assertRaisesRegex(gate.Refused, 'PR #12 must be merged'):
            pre_tag.check(self.api, self.source, [12])

    def test_exact_core_ci_and_packaging_proofs_are_required(self):
        self.core_run['head_sha'] = self.main
        with self.assertRaisesRegex(gate.Refused, 'successful core CI'):
            pre_tag.check(self.api, self.source, [12])
        self.core_run['head_sha'] = self.source
        self.api.pages.return_value = self.artifacts[:-1]
        with self.assertRaisesRegex(gate.Refused, 'missing/ambiguous main acceptance artifact'):
            pre_tag.check(self.api, self.source, [12])

    def test_cli_requires_explicit_scope_before_looking_up_github(self):
        for flags in ([], ['--require-pr', '0'], ['--no-required-prs', '--require-pr', '12'],
                      ['--no-required-prs', '--sign-personal-tag', '']):
            with self.subTest(flags=flags), patch('sys.argv', ['pre_tag', '--source', self.source, *flags]):
                with patch('sys.stderr'), self.assertRaises(SystemExit) as result:
                    pre_tag.main()
                self.assertEqual(result.exception.code, 2)

    def test_cli_never_signs_a_candidate_that_fails_preflight(self):
        argv = ['pre_tag', '--source', self.source, '--require-pr', '13',
                '--sign-personal-tag', 'v1.2.3']
        with (patch('sys.argv', argv), patch('sys.stderr'),
              patch.dict(os.environ, {'GH_TOKEN': 'fixture'}),
              patch.object(gate, 'GitHub', return_value=self.api),
              patch.object(pre_tag, 'sign_personal_tag') as sign,
              self.assertRaises(SystemExit) as result):
            pre_tag.main()
        self.assertEqual(result.exception.code, 1)
        sign.assert_not_called()

    def test_cli_signs_the_checked_candidate_and_reports_the_signer(self):
        argv = ['pre_tag', '--source', self.source, '--require-pr', '12',
                '--sign-personal-tag', 'v1.2.3']
        with (patch('sys.argv', argv), patch('builtins.print') as output,
              patch.dict(os.environ, {'GH_TOKEN': 'fixture'}),
              patch.object(gate, 'GitHub', return_value=self.api),
              patch.object(pre_tag.socket, 'gethostname', return_value='signing-host'),
              patch.object(pre_tag, 'sign_personal_tag') as sign):
            pre_tag.main()
        sign.assert_called_once_with('v1.2.3', self.source)
        receipt = json.loads(output.call_args.args[0])
        self.assertEqual(receipt['source_sha'], self.source)
        self.assertEqual(receipt['tag'], 'v1.2.3')
        self.assertEqual(receipt['signing_host'], 'signing-host')
        self.assertEqual(receipt['signing_fingerprint'], tag_signature.PERSONAL_FINGERPRINT)

    def test_personal_tag_refuses_card_backed_key_even_with_matching_fingerprint(self):
        fingerprint = tag_signature.PERSONAL_FINGERPRINT
        listing = 'sec:' + ':' * 13 + 'D27600012401:\nfpr:' + ':' * 8 + fingerprint + ':\n'
        with patch.object(pre_tag.subprocess, 'run', return_value=Mock(
            returncode=0, stdout=listing,
        )) as run, self.assertRaisesRegex(gate.Refused, 'unavailable locally'):
            pre_tag.sign_personal_tag('v1.2.3', self.source)
        run.assert_called_once()

    def test_personal_tag_uses_exact_software_key_and_fails_closed_when_locked(self):
        home = self.enterContext(tempfile.TemporaryDirectory(prefix='hennery-sign-', dir='/tmp'))
        self.enterContext(patch.dict(os.environ, {'GNUPGHOME': home}))
        gpg = ['gpg', '--no-options', '--batch', '--pinentry-mode', 'loopback']

        def generate(uid, passphrase):
            subprocess.run(
                gpg + ['--passphrase', passphrase, '--quick-gen-key', uid, 'ed25519', 'sign', '0'],
                check=True, capture_output=True,
            )
            result = subprocess.check_output(gpg + ['--with-colons', '--list-keys', uid], text=True)
            return next(line.split(':')[9] for line in result.splitlines() if line.startswith('fpr:'))

        self.addCleanup(subprocess.run, ['gpgconf', '--homedir', home, '--kill', 'gpg-agent'])
        pinentry = Path(home) / 'pinentry'
        pinentry.write_text('#!/bin/sh\ntouch "$GNUPGHOME/pinentry-called"\nexit 1\n')
        pinentry.chmod(0o700)
        Path(home, 'gpg-agent.conf').write_text(f'pinentry-program {pinentry}\n')
        available = generate('Available <available@example.invalid>', '')
        locked = generate('Locked <locked@example.invalid>', 'fixture passphrase')
        subprocess.run(['gpgconf', '--kill', 'gpg-agent'], check=True)
        self.run_git('config', 'user.name', 'Fixture')
        self.run_git('config', 'user.email', 'fixture@example.invalid')
        self.run_git('config', 'user.signingkey', locked)
        self.run_git('config', 'gpg.program', '/nonexistent/fixture-gpg')

        with patch.object(tag_signature, 'PERSONAL_FINGERPRINT', available):
            pre_tag.sign_personal_tag('v1.2.3', self.source)
        self.assertEqual(self.run_git('rev-parse', 'v1.2.3^{commit}'), self.source)
        signature = subprocess.run(
            self.git + ['-c', 'gpg.format=openpgp', '-c', f'gpg.openpgp.program={pre_tag.GPG}',
                        'verify-tag', '--raw', 'v1.2.3'],
            check=True, capture_output=True, text=True,
        )
        self.assertIn('[GNUPG:] VALIDSIG ' + available, signature.stderr)

        with (patch.object(tag_signature, 'PERSONAL_FINGERPRINT', locked),
              self.assertRaisesRegex(gate.Refused, 'unlock it on Personal')):
            pre_tag.sign_personal_tag('v1.2.4', self.source)
        self.assertEqual(self.run_git('tag', '--list', 'v1.2.4'), '')
        self.assertFalse(Path(home, 'pinentry-called').exists())
