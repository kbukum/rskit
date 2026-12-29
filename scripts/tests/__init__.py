"""Tests for repository Python tooling."""

import sys
from pathlib import Path

# Test modules import the `rskit_tool` package from `scripts/`.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
