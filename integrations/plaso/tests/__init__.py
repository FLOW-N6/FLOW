# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the Plaso plugin; run without a Plaso installation (see plaso_shim.py)."""

import os
import sys

PLUGIN_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "plaso_plugin")
DATA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "data")
if PLUGIN_DIR not in sys.path:
    sys.path.insert(0, PLUGIN_DIR)
