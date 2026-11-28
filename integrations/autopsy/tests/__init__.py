# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the Autopsy ingest module; run with CPython without Autopsy (see autopsy_mock.py)."""

import os
import sys

MODULE_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "FlowN6Jsonl")
DATA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "data")
if MODULE_DIR not in sys.path:
    sys.path.insert(0, MODULE_DIR)
