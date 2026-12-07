#!/usr/bin/env python3
"""Check paired coverage and ownership scaling; emit per-phase before/after CSV.

RSS/heap are evidence, never pass/fail thresholds. Optional retry roots override
an incomplete case with a completed rerun without hiding its original output.
"""
import argparse
import csv
import json
from pathlib import Path
import sys


def load(roots):
    cases = {}
    for root in roots:
        for path in sorted(root.glob('*/summary.json')):
            value = json.loads(path.read_text())
            if value.get('status') == 'passed':
                cases[path.parent.name] = value
    return cases


def ownership(cases):
    for mode in ('remote', 'local'):
        small = cases[f'{mode}-t16-w64k-normal-c1']['observer_resources']['peaks']
        wide = cases[f'{mode}-t16-w256k-normal-c1']['observer_resources']['peaks']
        long = cases[f'{mode}-t64-w256k-normal-c1']['observer_resources']['peaks']
        assert small['raw_rows'] == wide['raw_rows'], (mode, small, wide)
        # Content width must not become retained descriptor/control state.
        for key in ('metadata_bytes', 'projection_bytes', 'control_identity_bytes'):
            assert abs(small[key] - wide[key]) <= 4096, (mode, key, small[key], wide[key])
        assert long['raw_rows'] > wide['raw_rows'], (mode, long, wide)
        # Same payload width at 4x rows must not create a transcript-sized group
        # or read cache. Allow two groups' size to accommodate fixture changes.
        for key in ('decoded_group_bytes', 'decoded_record_bytes'):
            assert long[key] <= 2 * wide[key], (mode, key, long[key], wide[key])
        for key in ('metadata_bytes', 'projection_bytes'):
            assert long[key] <= 8 * wide[key], (mode, key, long[key], wide[key])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    parser.add_argument('--before-retry', type=Path, action='append', default=[])
    parser.add_argument('--after-retry', type=Path, action='append', default=[])
    args = parser.parse_args()
    before = load([args.before, *args.before_retry])
    after = load([args.after, *args.after_retry])
    assert len(before) == 35 and before.keys() == after.keys(), (len(before), len(after), before.keys() ^ after.keys())
    ownership(after)
    fields = ['case', 'phase', 'seed_mib', 'before_gets', 'after_gets', 'before_ms', 'after_ms',
              'before_rss_peak_mib', 'after_rss_peak_mib', 'before_heap_peak_mib', 'after_heap_peak_mib',
              'before_rss_median_mib', 'after_rss_median_mib', 'before_heap_median_mib', 'after_heap_median_mib']
    writer = csv.DictWriter(sys.stdout, fieldnames=fields, lineterminator='\n')
    writer.writeheader()
    for case in sorted(before):
        b, a = before[case], after[case]
        assert b['seed_rows'] == a['seed_rows'] and b['seed_payload_bytes'] == a['seed_payload_bytes'], case
        for key in ('mode', 'turns', 'width', 'clients', 'reader', 'stall_sec', 'retain_sec',
                    'reap_sec', 'reconnect', 'refresh', 'nats', 'heap'):
            assert b['args'][key] == a['args'][key], (case, key)
        assert a['args']['require_resources'], (case, 'resource assertions were disabled')
        if a['args']['mode'] == 'wake':
            assert all(p['raw_get_requests'] == 0 for p in a['phases']), case
        else:
            assert a['observer_resources']['structural_assertions'] == 'passed', case
        if a['args']['mode'] in ('remote', 'idle'):
            # These fixtures have no worker-generated content or identities.
            snapshots = lambda value: [[row['content_sha256'] for row in client
                                        if row['tag'] == 'MESSAGES_SNAPSHOT']
                                       for client in value['sse']]
            assert snapshots(b) == snapshots(a), (case, 'snapshot content changed')
        bp = {p['name']: p for p in b['phases']}
        ap = {p['name']: p for p in a['phases']}
        assert bp.keys() == ap.keys(), (case, bp.keys(), ap.keys())
        for name, old in bp.items():
            new = ap[name]
            row = dict(case=case, phase=name, seed_mib=round(a['seed_payload_bytes']/2**20, 3),
                       before_gets=old['raw_get_requests'], after_gets=new['raw_get_requests'],
                       before_ms=round(old.get('ready_ms', old['ms']), 3),
                       after_ms=round(new.get('ready_ms', new['ms']), 3))
            for metric in ('rss_peak', 'heap_peak', 'rss_median', 'heap_median'):
                for prefix, phase in (('before', old), ('after', new)):
                    row[f'{prefix}_{metric}_mib'] = round(phase[f'{metric}_bytes']/2**20, 3)
            writer.writerow(row)
    print('35 paired cases; descriptor/cache/group scaling assertions passed', file=sys.stderr)


if __name__ == '__main__':
    main()
