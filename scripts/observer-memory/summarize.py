#!/usr/bin/env python3
"""Generate compact table; full evidence remains in each case's raw files."""
import argparse
import csv
import json
from pathlib import Path
import sys

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('matrix', type=Path)
a = p.parse_args()
fields = ['case', 'status', 'seed_rows', 'seed_payload_mib', 'phase', 'ready_ms', 'window_ms',
          'raw_gets', 'seq_gets', 'raw_get_span_ms', 'rss_peak_mib', 'rss_median_mib',
          'heap_peak_mib', 'heap_median_mib', 'lifetime_rss_hwm_mib', 'gated_sendq_mib',
          'sse_alive']
w = csv.DictWriter(sys.stdout, fieldnames=fields, lineterminator='\n')
w.writeheader()
for path in sorted(a.matrix.glob('*/summary.json')):
    s = json.loads(path.read_text())
    if s.get('status') != 'passed':
        w.writerow({'case': path.parent.name, 'status': 'failed/incomplete'})
        continue
    for phase in s['phases']:
        mib = lambda key: round(phase[key]/2**20, 3)
        w.writerow(dict(case=path.parent.name, status='passed', seed_rows=s['seed_rows'],
                        seed_payload_mib=round(s['seed_payload_bytes']/2**20, 3),
                        phase=phase['name'], ready_ms=round(phase['ready_ms'], 3) if 'ready_ms' in phase else '',
                        window_ms=round(phase['ms'], 3), raw_gets=phase['raw_get_requests'],
                        seq_gets=phase.get('raw_get_explicit_seq', ''),
                        raw_get_span_ms=round(phase['first_to_last_raw_get_ms'], 3)
                        if phase['first_to_last_raw_get_ms'] is not None else '',
                        rss_peak_mib=mib('rss_peak_bytes'), rss_median_mib=mib('rss_median_bytes'),
                        heap_peak_mib=mib('heap_peak_bytes'), heap_median_mib=mib('heap_median_bytes'),
                        lifetime_rss_hwm_mib=mib('lifetime_hwm_bytes'), gated_sendq_mib=mib('gated_sendq_peak_bytes'),
                        sse_alive=phase.get('sse_connections_alive', '')))
