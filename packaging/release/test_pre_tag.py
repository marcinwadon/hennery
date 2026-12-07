from contextlib import chdir
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import gate
import pre_tag
import qualified_main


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
        for flags in ([], ['--require-pr', '0'], ['--no-required-prs', '--require-pr', '12']):
            with self.subTest(flags=flags), patch('sys.argv', ['pre_tag', '--source', self.source, *flags]):
                with patch('sys.stderr'), self.assertRaises(SystemExit) as result:
                    pre_tag.main()
                self.assertEqual(result.exception.code, 2)
