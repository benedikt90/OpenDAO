#!/usr/bin/env python3
"""Audit engine environment literals against the launcher registry and explicit exclusions.

Run from any directory: python3 crates/launcher/scripts/audit_features.py
The broad literal scan includes tests and resource identifiers, so those are deliberately
listed below. A newly introduced literal must be classified, not silently ignored.
"""
from pathlib import Path
import re
import sys

root = Path(__file__).resolve().parents[3]
registry = (root / 'crates/launcher/src/features.rs').read_text()
registered = set(re.findall(r'name: "((?:ORIGINS|DAO)_[A-Z0-9_]+)"', registry))
# Installation, save and output directories are managed elsewhere or are operational.
operational = {'DAO_PATH', 'DAO_SAVES', 'DAO_SETTINGS', 'DAO_SCREENSHOTS'}
# These strings appear only in tests, asset identifiers, or dedicated harnesses.
excluded = set('''DAO_CONV DAO_FARTHER DAO_GEAR DAO_M2DA_IDS DAO_MODEL DAO_OFF
DAO_PRC_CP_1 DAO_PRC_CP_2 DAO_PRC_EP_1 DAO_PRC_PROMO_1 DAO_PRC_PROMO_EDG
DAO_PROFILE DAO_ROOM DAO_SAVE DAO_SLOTS DAO_TEST_SAVE DAO_VERBOSE DAO_VFX_EMITTER
DAO_VFX_MODEL ORIGINS_MUSIC_OUT



 ORIGINS_TERRAIN_WIREFRAME'''.split())
found = set()
for crate in ('viewer', 'origins-engine', 'dragonage', 'flash'):
    for source in (root / 'crates' / crate / 'src').rglob('*.rs'):
        found.update(re.findall(r'"((?:ORIGINS|DAO)_[A-Z0-9_]+)"', source.read_text()))
missing = found - registered - operational - excluded
stale = registered - found
if missing or stale:
    if missing:
        print('Unclassified engine literals:', ', '.join(sorted(missing)))
    if stale:
        print('Registry entries no longer found:', ', '.join(sorted(stale)))
    sys.exit(1)
print(f'Feature audit passed: {len(registered)} controls; {len(operational)} operational and {len(excluded)} test/resource literals excluded.')
