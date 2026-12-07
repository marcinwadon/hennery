import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import gate
import tag_signature


class TagSignature(unittest.TestCase):
    def test_only_pinned_nonexpired_valid_signature_is_accepted(self):
        for pinned in tag_signature.FINGERPRINTS:
            good = '[GNUPG:] VALIDSIG ' + pinned + ' 2026-10-15 123 0 4 0 1 10 00\n'
            with self.subTest(pinned=pinned):
                self.assertEqual(tag_signature.check_status(0, good), pinned)
            for code, status in [(1, good), (0, good.replace(pinned, 'a' * 40)), (0, ''), (0, good + '[GNUPG:] EXPKEYSIG old\n'), (0, good + '[GNUPG:] REVKEYSIG old\n'), (0, good + good)]:
                with self.subTest(pinned=pinned, code=code, status=status), self.assertRaises(gate.Refused):
                    tag_signature.check_status(code, status)

    def test_two_pinned_signers_on_one_tag_are_refused(self):
        both = ''.join('[GNUPG:] VALIDSIG ' + pinned + ' 2026 1 0\n' for pinned in tag_signature.FINGERPRINTS)
        with self.assertRaises(gate.Refused):
            tag_signature.check_status(0, both)

    def test_the_pins_are_two_distinct_full_fingerprints_and_the_keyfile_holds_both(self):
        self.assertEqual(len(set(tag_signature.FINGERPRINTS)), 2)
        keyfile = Path(tag_signature.__file__).with_name('maintainer.asc')
        with tempfile.TemporaryDirectory() as home:
            os.chmod(home, 0o700)
            listing = subprocess.run(['gpg', '--batch', '--no-options', '--homedir', home, '--with-colons', '--with-subkey-fingerprints', '--show-keys', str(keyfile)], check=True, capture_output=True, text=True).stdout
        held = {line.split(':')[9] for line in listing.splitlines() if line.startswith('fpr:')}
        for pinned in tag_signature.FINGERPRINTS:
            self.assertIn(pinned, held)

    def test_live_fetched_tag_object_signature_and_exact_commit_are_bound(self):
        for signer in tag_signature.FINGERPRINTS:
            with self.subTest(signer=signer):
                self.live_fetched_tag(signer)

    def live_fetched_tag(self, signer):
        def backend(args, **kwargs):
            if 'init' in args:
                self.assertIn('--bare', args)
                self.assertIn('--template=', args)
                out = ''
            elif 'fetch' in args:
                self.assertIn('https://github.com/' + gate.REPOSITORY + '.git', args)
                out = ''
            elif 'rev-parse' in args:
                out = 'b' * 40 + '\n'
            elif 'cat-file' in args:
                out = 'object ' + 'a' * 40 + '\ntype commit\ntag v0.1.0\ntagger Maintainer\n\nmessage\n'
            elif 'verify-tag' in args:
                return subprocess.CompletedProcess(args, 0, '', '[GNUPG:] VALIDSIG ' + signer + ' 2026 1 0\n')
            else:
                self.assertIn('--no-autostart', args)
                out = ''
            return subprocess.CompletedProcess(args, 0, out, '')
        with patch.object(tag_signature.subprocess, 'run', side_effect=backend):
            proof = tag_signature.verify('v0.1.0', 'a' * 40, 'b' * 40)
            self.assertEqual(proof['fingerprint'], signer)
            for tag, commit, obj in [('v0.1.0', 'c' * 40, 'b' * 40), ('v9.0.0', 'a' * 40, 'b' * 40), ('v0.1.0', 'a' * 40, 'c' * 40)]:
                with self.subTest(tag=tag, commit=commit, obj=obj), self.assertRaises(gate.Refused):
                    tag_signature.verify(tag, commit, obj)
