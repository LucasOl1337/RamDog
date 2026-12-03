"""The pre-tag check must fail closed without tagging or contacting a remote."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

GATE = Path(__file__).resolve().parents[1] / 'scripts' / 'check-main-build'


class ReleaseGate(unittest.TestCase):
    def check_run(self, result, success):
        with tempfile.TemporaryDirectory() as tmp:
            gh = Path(tmp) / 'gh'
            gh.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$ARGS"\nprintf "%s" "$RESULT"\n')
            gh.chmod(0o755)
            args = Path(tmp) / 'args'
            sha = 'a' * 40
            env = dict(os.environ, PATH=tmp + ':' + os.environ['PATH'], ARGS=str(args), RESULT=result)
            proc = subprocess.run([GATE, sha], env=env, capture_output=True)
            self.assertEqual(proc.returncode == 0, success)
            argv = args.read_text().splitlines()
            for flag, expected in [('--branch', 'main'), ('--commit', sha), ('--event', 'push'), ('--workflow', 'release.yml')]:
                self.assertEqual(argv[argv.index(flag) + 1], expected)

    def test_green_main_push(self):
        self.check_run('success', True)

    def test_failed_or_not_completed(self):
        self.check_run('failure', False)
        self.check_run('', False)


if __name__ == '__main__':
    unittest.main()
