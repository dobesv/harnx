#!/usr/bin/env python3
"""Summarize opt-in observer ownership diagnostics from production server logs.

Sizes named decoded_* are JSON payload-size proxies, not allocator bytes. RSS
and mallinfo2 remain separate measurements in measure.py.
"""
import re


def summarize(path, required=False):
    peaks = {}
    samples = 0
    for line in path.read_text(errors='replace').splitlines():
        if 'observer_resource ' not in line:
            continue
        samples += 1
        values = {key: int(value) for key, value in re.findall(r'(\w+)=(\d+)', line)}
        for key, value in values.items():
            peaks[key] = max(peaks.get(key, 0), value)
        if 'queue_bytes' in values:
            assert values['queue_bytes'] <= values['byte_limit'], values
            assert values['queue_count'] <= values['count_limit'], values
            assert values['oversized'] <= 1, values
        if 'output_chunk_bytes' in values:
            assert values['output_chunk_bytes'] <= values['output_chunk_limit'], values
            assert values['output_occupied_slots'] <= values['output_slot_limit'], values
        if 'local_retained_count' in values:
            assert values['local_retained_count'] <= 64, values
        if 'cache_records' in values:
            assert values['cache_records'] <= 1, values
        if 'window_records' in values:
            assert values['window_records'] <= values['window_record_limit'], values
            # Fixture broker's unchanged max_payload is 1 MiB. Window stops
            # after including the one row crossing its existing byte limit.
            assert values['window_raw_bytes'] <= values['window_byte_limit'] + 1024 * 1024, values
    if required:
        assert samples, f'no observer diagnostics in {path}'
        assert 'window_records' in peaks, f'bounded read path not observed: {path}'
    return {'samples': samples, 'peaks': peaks,
            'structural_assertions': 'passed' if samples else 'unavailable in pinned baseline'}
