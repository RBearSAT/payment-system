"""End-to-end regression test for the whole payment system: runs the tests/regression/
package (harness.py starts the stack, areas/ holds one module per area, __main__.py runs
them in order).

    python tests/regression.py            # build, run, clean up
    python tests/regression.py --keep     # keep the logs, keys and outbox files afterwards
    python tests/regression.py --no-build # use the debug binaries already built
    python tests/regression.py --only billers,web  # just those areas (and what they need)

The same as `python -m regression` from tests/.
"""
import os
import runpy
import sys

if __name__ == "__main__":
    # The package next to this file (a package wins over this module of the same name).
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    sys.modules.pop("regression", None)
    runpy.run_module("regression", run_name="__main__", alter_sys=True)
