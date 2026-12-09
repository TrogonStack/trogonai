import os
from pathlib import Path
import sys
import tempfile
import unittest

from concurrent_builds import measure_builds


class CompletionTimes(unittest.TestCase):
    def test_second_child_finishes_while_first_is_still_running(self):
        with tempfile.TemporaryDirectory() as cwd:
            # The first child can complete only after the second creates the marker.
            slow = "import os,time\nwhile not os.path.exists('ready'): time.sleep(.01)\ntime.sleep(.4)"
            fast = "open('ready', 'w').close()"
            commands = [([sys.executable, "-c", code], Path(cwd), os.environ)
                        for code in (slow, fast)]
            first, second = measure_builds(commands)
            self.assertGreater(first - second, .2)


if __name__ == "__main__":
    unittest.main()
