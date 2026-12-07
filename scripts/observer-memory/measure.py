#!/usr/bin/env python3
"""Isolated production HTTP observer resource probe; Linux + Python stdlib."""
import argparse
import asyncio as A
import base64
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import statistics
import subprocess
import time
import uuid

HERE = Path(__file__).resolve().parent
now = time.monotonic_ns


def encode(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(',', ':')).encode()


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


class Nats:
    @classmethod
    async def connect(cls, port, name, on_message=None):
        me = cls()
        me.r, me.w = await A.open_connection('127.0.0.1', port)
        me.pongs = A.Queue()
        me.responses = A.Queue()
        me.on_message = on_message
        check((await me.r.readline()).startswith(b'INFO '), 'missing NATS INFO')
        me.task = A.create_task(me.read())
        me.w.write(b'CONNECT ' + encode({'name': name, 'lang': 'python', 'version': '1',
                                          'protocol': 1, 'headers': True, 'verbose': False}) + b'\r\n')
        me.inbox = '_INBOX.3251.' + name
        me.w.write(f'SUB {me.inbox} 1\r\n'.encode())
        await me.flush()
        return me

    async def read(self):
        while line := await self.r.readline():
            cols = line.strip().split()
            if cols[0] == b'PING':
                self.w.write(b'PONG\r\n')
            elif cols[0] == b'PONG':
                self.pongs.put_nowait(True)
            elif cols[0] in (b'MSG', b'HMSG'):
                size = int(cols[-1])
                body = await self.r.readexactly(size)
                check(await self.r.readexactly(2) == b'\r\n', 'NATS message trailer')
                if cols[0] == b'HMSG':
                    body = body[int(cols[-2]):]
                if cols[2] == b'1':
                    self.responses.put_nowait(body)
                elif self.on_message is not None:
                    self.on_message(cols[1].decode(), body)
            elif cols[0] == b'-ERR':
                raise RuntimeError(line)
        raise RuntimeError('NATS EOF')

    async def flush(self):
        self.w.write(b'PING\r\n')
        await self.w.drain()
        await A.wait_for(self.pongs.get(), 10)
        if self.task.done():
            self.task.result()

    async def sub(self, subject):
        self.w.write(f'SUB {subject} 2\r\n'.encode())
        await self.flush()

    async def pub(self, subject, body, reply='', headers=None):
        target = f'{subject} {reply}' if reply else subject
        if headers:
            h = ('NATS/1.0\r\n' + ''.join(f'{k}: {v}\r\n' for k, v in headers.items()) + '\r\n').encode()
            self.w.write(f'HPUB {target} {len(h)} {len(h)+len(body)}\r\n'.encode() + h + body + b'\r\n')
        else:
            self.w.write(f'PUB {target} {len(body)}\r\n'.encode() + body + b'\r\n')
        await self.w.drain()

    async def rpc(self, subject, body, headers=None):
        await self.pub(subject, body, self.inbox, headers)
        result = json.loads(await A.wait_for(self.responses.get(), 15))
        check('error' not in result, f'{subject}: {result.get("error")}')
        return result

    async def close(self):
        self.task.cancel()
        with contextlib.suppress(A.CancelledError):
            await self.task
        self.w.close()
        with contextlib.suppress(ConnectionError):
            await self.w.wait_closed()


class Seed:
    def __init__(self, nats, turns, width):
        self.nats, self.turns, self.width = nats, turns, width
        self.digest = hashlib.sha256()
        self.seq = 0
        self.bytes = 0

    async def prepare(self, sid):
        self.key = hashlib.sha256(encode(['allowed', sid])).hexdigest()
        self.stream = 'SESSION_' + hashlib.sha256(self.key.encode()).hexdigest()
        self.subject = f'sessions.{self.key}.log'
        self.advisory = f'sessions.{self.key}.events'
        self.read_invalidation = f'harnx.session.{self.key}.read.invalidated'
        self.raw_get = f'$JS.API.STREAM.MSG.GET.{self.stream}'
        await self.nats.rpc(f'$JS.API.STREAM.CREATE.{self.stream}', encode({
            'name': self.stream, 'subjects': [self.subject], 'storage': 'file',
            'retention': 'limits', 'num_replicas': 1, 'duplicate_window': 120_000_000_000,
        }))
        for t in range(self.turns):
            tag = f'{t:05d}'
            prompt = await self.message('user', f'user-{tag}', f'prompt-{tag}')
            await self.append({'type': 'tool_calls', 'text': 'tool requested',
                               'calls': [{'name': 'bench_echo', 'arguments': {'text': self.payload('args', t)},
                                          'id': f'call-{tag}'}], 'fence_token': 1})
            await self.append({'type': 'tool_results', 'results': [{'name': 'bench_echo',
                               'id': f'call-{tag}', 'output': self.payload('tool', t)}]})
            await self.message('assistant', f'assistant-{tag}', self.payload('reply', t), fence_token=1)
            await self.append({'type': 'turn_end', 'through_seq': prompt, 'fence_token': 1})
        # Valid single-row edit of first assistant response. Valid rewind of a later
        # test-only assistant record; target precedes that record, remains in effective log.
        replacement = self.row('assistant', 'edit-replacement', 'edit-replacement-' + self.payload('edit', 0), fence_token=1)
        target = await self.append({'type': 'edit_entries', 'from': 4, 'to': 4,
                                    'replacements': [encode(replacement).decode()]})
        # TurnEnd is stripped from canonical effective rows; rewind to an actual effective
        # sequence (the replacement belongs to this EditEntries physical sequence).
        await self.message('assistant', 'rewind-probe', 'must not appear', fence_token=1)
        await self.append({'type': 'rewind', 'after_seq': target})

    def payload(self, kind, turn):
        tag = f'{kind}-{turn:05d} '
        block = f'{tag}q \\ " \n 0123456789 '
        return (block * (self.width // len(block) + 1))[:self.width]

    @staticmethod
    def row(role, id_, text, **kw):
        return {'type': 'message', 'role': role, 'id': id_, 'content': text, **kw}

    async def message(self, role, id_, text, **kw):
        return await self.append(self.row(role, id_, text, **kw))

    async def append(self, row):
        # JSON flow syntax is valid YAML; the production reader uses serde_yaml.
        wire = encode(row)
        ack = await self.nats.rpc(self.subject, wire, {'Nats-Expected-Last-Sequence': self.seq,
                                                      'Nats-Msg-Id': f'seed-{self.seq+1}'})
        self.seq += 1
        check(ack['stream'] == self.stream and ack['seq'] == self.seq, ack)
        self.digest.update(wire + b'\n')
        self.bytes += len(wire)
        return self.seq

    async def adv(self, seq, event):
        await self.nats.pub(self.advisory, encode({'after_seq': seq, 'event': event}))
        await self.nats.flush()


class SSE:
    def __init__(self, port, path, mode, run_id, stalled):
        self.port, self.path, self.mode, self.run_id, self.stalled = port, path, mode, run_id, stalled
        self.records = []
        self.snapshots = []
        self.snapshot_wires = []
        self.gated = False
        self.prompted = False
        self.updated = []
        self.update = A.Event()
        self.pending = bytearray()
        self.task = None
        self.eof = False

    async def send(self, prompt=None):
        self.prompted = prompt is not None
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        if self.stalled:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 16384)
        self.rcvbuf = sock.getsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF)
        sock.setblocking(False)
        await A.get_running_loop().sock_connect(sock, ('127.0.0.1', self.port))
        self.conn_port = sock.getsockname()[1]
        self.reader, self.writer = await A.open_connection(sock=sock, limit=8192)
        if self.stalled:
            self.gate()
        method = 'GET' if self.mode == 'wake' else 'POST'
        self.body = b'' if method == 'GET' else encode({
            'threadId': '00000000-0000-4000-8000-000000003251', 'runId': self.run_id,
            'messages': [] if prompt is None else [{'id': '3251-local-input',
                                                     'role': 'user', 'content': prompt}],
        })
        self.t_send = now()
        self.writer.write((f'{method} {self.path} HTTP/1.1\r\nHost: 127.0.0.1:{self.port}\r\n'
                           'x-user: baseline\r\nAccept: text/event-stream\r\n'
                           'Content-Type: application/json\r\n'
                           f'Content-Length: {len(self.body)}\r\n\r\n').encode() + self.body)
        await self.writer.drain()
        if not self.stalled:
            self.release()

    def gate(self):
        self.writer.transport.pause_reading()
        self.gated = True

    def ungate(self):
        self.gated = False
        self.writer.transport.resume_reading()

    def release(self):
        self.t_release = now()
        if self.gated:
            self.ungate()
        self.task = A.create_task(self.read())
        self.task.add_done_callback(lambda _: self.update.set())

    async def read(self):
        headers = await self.reader.readuntil(b'\r\n\r\n')
        self.t_headers = now()
        if not headers.startswith(b'HTTP/1.1 200 '):
            raise RuntimeError(f'{self.path}: {headers!r} {await self.reader.read(4096)!r}')
        check(b'content-type: text/event-stream' in headers.lower(), headers)
        check(b'transfer-encoding: chunked' in headers.lower(), headers)
        while line := await self.reader.readline():
            n = int(line.split(b';')[0], 16)
            if not n:
                break
            while n:
                piece = await self.reader.readexactly(min(n, 64*1024))
                n -= len(piece)
                prev = max(0, len(self.pending)-1)
                self.pending.extend(piece)
                while (end := self.pending.find(b'\n\n', prev)) >= 0:
                    frame = self.pending[:end]
                    del self.pending[:end+2]
                    self.consume(frame)
                    prev = 0
            check(await self.reader.readexactly(2) == b'\r\n', 'HTTP chunk trailer')
        self.eof = True

    def consume(self, frame):
        received = now()
        # Keep parsing/hash costs out of measured wall time. Verify complete JSON
        # against these framing-level observations after all measured phases.
        if frame.startswith(b'data: ') and re.search(rb'"type"\s*:\s*"MESSAGES_SNAPSHOT"', frame[:1024]):
            detail = {'ns': received, 'tag': 'MESSAGES_SNAPSHOT', 'bytes': len(frame),
                      'has_edit': b'edit-replacement-' in frame,
                      'has_rewind_probe': b'must not appear' in frame,
                      'has_completion': b'3251-completion-reply' in frame,
                      'has_compaction': b'3251-compaction-summary' in frame}
            self.snapshots.append(detail)
            self.snapshot_wires.append(frame)
            self.records.append(detail)
            self.update.set()
            return
        event_name = None
        data = None
        for line in frame.split(b'\n'):
            if line.startswith(b'event: '):
                event_name = line[7:].decode()
            if line.startswith(b'data: '):
                data = line[6:]
        if data is None:
            return
        value = json.loads(data)
        tag = value.get('type', event_name)
        if tag == 'CUSTOM':
            tag = value['name']
        detail = {'ns': received, 'tag': tag, 'bytes': len(frame)}
        check(tag != 'MESSAGES_SNAPSHOT', 'snapshot discriminator absent from prefix')
        if tag == 'session-updated':
            detail['after_seq'] = value['after_seq']
            self.updated.append(value['after_seq'])
        elif tag == 'session_attach_boundary':
            detail['attached_seq'] = value['value']['attached_seq']
        elif tag in ('RUN_ERROR', 'session_history_warning'):
            detail['value'] = value
        self.records.append(detail)
        self.update.set()

    def validate_snapshots(self):
        for detail, wire in zip(self.snapshots, self.snapshot_wires):
            rows = json.loads(wire[6:])['messages']
            semantic_rows = [{k: v for k, v in row.items() if k != 'id' or
                              (row.get('role') != 'tool' and 'toolCalls' not in row)} for row in rows]
            detail['content_sha256'] = hashlib.sha256(encode([{k: v for k, v in row.items() if k != 'id'} for row in rows])).hexdigest()
            detail.update(count=len(rows), roles=sorted({row['role'] for row in rows}),
                          snapshot_sha256=hashlib.sha256(encode(semantic_rows)).hexdigest())
        if self.snapshots and not self.prompted:
            check('tool' in self.snapshots[0]['roles'], self.snapshots[0])
        self.snapshot_wires.clear()

    async def wait(self, predicate, reason, timeout=120):
        async def until():
            while not predicate():
                if self.task.done():
                    self.task.result()
                    raise RuntimeError(f'EOF before {reason}: {self.records}')
                self.update.clear()
                await self.update.wait()
        try:
            await A.wait_for(until(), timeout)
        except TimeoutError as err:
            raise RuntimeError(f'timeout waiting for {reason}: {self.records}') from err

    def has(self, tag):
        return any(row['tag'] == tag for row in self.records)

    async def close(self):
        if self.task:
            self.task.cancel()
            with contextlib.suppress(A.CancelledError, ConnectionError):
                await self.task
        if hasattr(self, 'writer'):
            self.writer.close()
            with contextlib.suppress(ConnectionError):
                await self.writer.wait_closed()


class Sample:
    def __init__(self, root, pid, port, clients):
        self.root, self.pid, self.port, self.clients = root, pid, port, clients
        self.rows = []
        self.task = A.create_task(self.sample())

    async def sample(self):
        while True:
            stamp = now()
            status = Path(f'/proc/{self.pid}/status').read_text()
            rss = int(re.search(r'^VmRSS:\s+(\d+)', status, re.M)[1]) * 1024
            hwm = int(re.search(r'^VmHWM:\s+(\d+)', status, re.M)[1]) * 1024
            # Kernel send queue for gated clients, not userspace memory.
            targets = {c.conn_port for c in self.clients if c.gated and hasattr(c, 'conn_port')}
            sendq = 0
            if targets:
                for line in Path(f'/proc/{self.pid}/net/tcp').read_text().splitlines()[1:]:
                    cols = line.split()
                    if int(cols[1].split(':')[1],16) == self.port and int(cols[2].split(':')[1],16) in targets:
                        sendq += int(cols[4].split(':')[0],16)
            self.rows.append((stamp, rss, hwm, sendq))
            await A.sleep(.01)

    async def close(self):
        self.task.cancel()
        with contextlib.suppress(A.CancelledError):
            await self.task
        out = '\n'.join(','.join(map(str, row)) for row in self.rows)
        (self.root/'rss.csv').write_text('ns,rss_bytes,hwm_bytes,gated_sendq_bytes\n' + out + '\n')

    def stats(self, start, end):
        rows = [r for r in self.rows if start <= r[0] <= end]
        hp = [tuple(map(int, line.split(','))) for line in (self.root/'heap.csv').read_text().splitlines()]
        heap = [uord + large for ts, uord, large, _ in hp if start <= ts <= end]
        check(rows and heap, f'no RSS/heap samples in {start}:{end}')
        return {'rss_peak_bytes': max(r[1] for r in rows), 'rss_median_bytes': int(statistics.median(r[1] for r in rows)),
                'lifetime_hwm_bytes': max(r[2] for r in rows), 'gated_sendq_peak_bytes': max(r[3] for r in rows),
                'heap_peak_bytes': max(heap), 'heap_median_bytes': int(statistics.median(heap)),
                'rss_samples': len(rows), 'heap_samples': len(heap)}


async def until(fn, seconds, what):
    async def wait():
        while not (value := fn()):
            await A.sleep(.02)
        return value
    try:
        return await A.wait_for(wait(), seconds)
    except TimeoutError as err:
        raise RuntimeError(f'timeout: {what}') from err


def read_binding(log, proc, pattern):
    text = log.read_text(errors='replace')
    check(proc.poll() is None, f'{proc.args[0]} exited {proc.returncode}: {text[-4000:]}')
    return re.search(pattern, text, re.M)


def http_create(port, agent):
    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=30)
    try:
        conn.request('POST', f'/v1/agents/{agent}/sessions', headers={
            'x-user': 'baseline', 'Accept': 'application/json', 'Content-Type': 'application/json',
        }, body=b'{}')
        response = conn.getresponse()
        body = response.read()
        check(response.status == 201, f'create session: {response.status} {body!r}')
        return json.loads(body)['session_id']
    finally:
        conn.close()


class Mock:
    def __init__(self):
        self.requested = A.Event()
        self.release = A.Event()
        self.requests = []
        self.compaction_requested = A.Event()
        self.compaction_release = A.Event()

    async def handler(self, r, w):
        head = await r.readuntil(b'\r\n\r\n')
        length = int(re.search(rb'(?im)^content-length: (\d+)', head)[1])
        request = await r.readexactly(length)
        doc = json.loads(request)
        self.requests.append({'path': head.splitlines()[0].decode(), 'bytes': length,
                              'request_has_marker': b'3251-local-start' in request,
                              'model': doc.get('model')})
        if b'3251-mock-summary-system' in request:
            self.compaction_requested.set()
            await self.compaction_release.wait()
            if doc.get('stream'):
                body = (b'data: {"choices":[{"index":0,"delta":{"content":"3251-compaction-summary"},"finish_reason":null}]}\n\n'
                        b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
                        b'data: [DONE]\n\n')
                typ = b'text/event-stream'
            else:
                body = encode({'id':'3251-summary', 'object':'chat.completion', 'model':'test',
                               'choices':[{'index':0,'message':{'role':'assistant','content':'3251-compaction-summary'},
                                           'finish_reason':'stop'}],
                               'usage': {'prompt_tokens': 500, 'completion_tokens': 10, 'total_tokens': 510}})
                typ = b'application/json'
            w.write(b'HTTP/1.1 200 OK\r\nContent-Type: ' + typ + b'\r\nConnection: close\r\nContent-Length: '
                    + str(len(body)).encode() + b'\r\n\r\n' + body)
            await w.drain()
            w.close()
            await w.wait_closed()
            return
        self.requested.set()
        await self.release.wait()
        content = (
            b'data: {"choices":[{"index":0,"delta":{"content":"3251-completion-reply"},"finish_reason":null}]}\n\n'
            b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
            b'data: [DONE]\n\n'
        )
        w.write(b'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: '
                + str(len(content)).encode() + b'\r\n\r\n' + content)
        await w.drain()
        w.close()
        await w.wait_closed()


def build_config(root, cluster_port, mock_port):
    for d in ('config/agents', 'config/clients', 'config/nats_servers', 'data', 'state', 'assets', 'home'):
        (root/d).mkdir(parents=True)
    (root/'config/config.yaml').write_text('model: mock:test\n')
    (root/'config/clients/mock.yaml').write_text(
        f'type: openai-compatible\nname: mock\napi_base: http://127.0.0.1:{mock_port}/v1\n'
        'api_key: test\nmodels:\n  - name: test\n    type: chat\n    max_input_tokens: 1000000000\n    max_output_tokens: 1024\n')
    (root/'config/agents/allowed.md').write_text(
        '---\nmodel: mock:test\nrole: assistant\nstream: true\n---\nTest agent.\n')
    for name in ('default', 'remote'):
        (root/f'config/nats_servers/{name}.yaml').write_text(
            f'url: nats://127.0.0.1:{cluster_port}\nagents:\n  - name: allowed\n    role: assistant\n')
    (root/'assets/index.html').write_text('isolated fixture\n')
    return dict(PATH=os.getenv('PATH', '/usr/bin:/bin'), HOME=str(root/'home'),
                HARNX_CONFIG_DIR=str(root/'config'), HARNX_DATA_DIR=str(root/'data'),
                HARNX_STATE_DIR=str(root/'state'), HARNX_NATS_SERVER='default',
                HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS='600',
                NO_PROXY='127.0.0.1,localhost', no_proxy='127.0.0.1,localhost')


async def scenario(args):
    root = args.out.resolve()
    root.mkdir(parents=True, exist_ok=False)
    (root/'ports').mkdir()
    children = []
    clients, all_clients = [], []
    nt = []
    requests = []
    phases = []
    sampler = None
    mock_server = None
    summary = {'args': {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()},
               'phases': phases, 'read_transport': 'exact $JS.API.STREAM.MSG.GET.<session stream>'}

    def start(name, argv, env):
        with (root/(name + '.log')).open('wb') as f:
            proc = subprocess.Popen(argv, env=env, cwd=root, stdin=subprocess.DEVNULL,
                                    stdout=f, stderr=f, start_new_session=True)
        children.append(proc)
        (root/(name + '.command.json')).write_bytes(encode({'argv': argv, 'env': env, 'pid': proc.pid}) + b'\n')
        return proc

    async def reads_phase(name, start, end):
        await tap.flush()
        captured = [(t, seq) for t, seq in requests if start <= t <= end]
        p = {'name': name, 'start_ns': start, 'end_ns': end, 'ms': (end-start)/1e6,
             'raw_get_requests': len(captured), 'raw_get_explicit_seq': sum(q.get('seq') is not None for _, q in captured),
             'raw_get_unique_seqs': len({q['seq'] for _, q in captured if q.get('seq') is not None}),
             'first_to_last_raw_get_ms': (captured[-1][0]-captured[0][0])/1e6 if captured else None}
        p.update(sampler.stats(start, end))
        phases.append(p)
        return p

    async def attach(label, count, gate, attached_seq):
        batch = [SSE(port, path + ('/events' if args.mode == 'wake' else ''), args.mode,
                     str(uuid.uuid5(uuid.NAMESPACE_OID, f'3251-{label}-{i}')), gate)
                 for i in range(count)]
        clients.extend(batch)
        all_clients.extend(batch)
        begin = now()
        await A.gather(*(c.send() for c in batch))
        if gate:
            await A.sleep(args.stall_sec)
            for c in batch:
                c.release()
        if args.mode == 'wake':
            # Headers can wait for the first SSE data. Re-publish same pair until receipt,
            # exercising subscribe readiness, stale rejection and equal-stamp dedup.
            async def wake_until():
                while not all(c.has('read-updated') and c.updated for c in batch):
                    for c in batch:
                        if c.task.done():
                            c.task.result()
                            raise RuntimeError('wake-up route closed')
                    await seed.adv(attached_seq-1, {'Model': {'MessageChunk': {'blocks': [{'Text': 'stale'}]}}})
                    await seed.adv(attached_seq, {'Model': {'MessageChunk': {'blocks': [{'Text': 'equal'}]}}})
                    await seed.adv(attached_seq, {'Model': {'MessageChunk': {'blocks': [{'Text': 'dup'}]}}})
                    await nats.pub(seed.read_invalidation, b'')
                    await nats.flush()
                    await A.sleep(.025)
            await A.wait_for(wake_until(), 120)
            for c in batch:
                check(c.updated == [attached_seq], f'advisory fence/dedup mismatch: {c.updated}')
            ready = max(max(next(x['ns'] for x in c.records if x['tag'] == tag)
                            for tag in ('read-updated', 'session-updated')) for c in batch)
        else:
            await A.gather(*(c.wait(lambda c=c: c.snapshots, 'initial snapshot') for c in batch))
            for c in batch:
                row = c.snapshots[0]
                check(row['has_edit'] and not row['has_rewind_probe'], row)
                check(row['bytes'] > args.turns * args.width, row)
                boundary = next(x for x in c.records if x['tag'] == 'session_attach_boundary')
                check(boundary['attached_seq'] == attached_seq, boundary)
            ready = max(c.snapshots[0]['ns'] for c in batch)
        await A.sleep(.1)  # include HTTP/producer cleanup immediately after ready in attach peak
        p = await reads_phase(label, begin, now())
        p['ready_ms'] = (ready-begin)/1e6
        p['request_to_headers_ms'] = [(c.t_headers-c.t_send)/1e6 for c in batch]
        p['release_to_headers_ms'] = [(c.t_headers-c.t_release)/1e6 for c in batch]
        p['request_to_ready_ms'] = [((max(next(x['ns'] for x in c.records if x['tag'] == tag)
                                         for tag in ('read-updated', 'session-updated'))
                                     if args.mode == 'wake' else c.snapshots[0]['ns'])-c.t_send)/1e6 for c in batch]
        p['gate_ms'] = [(c.t_release-c.t_send)/1e6 for c in batch]
        p['rcvbuf_bytes'] = [c.rcvbuf for c in batch]
        if gate:
            check(p['gated_sendq_peak_bytes'] > 0 or args.mode == 'wake', f'{label}: no socket send queue under gate')
        r0 = now()
        await A.sleep(args.retain_sec)
        r1 = now()
        for c in batch:
            if args.mode == 'idle':
                check(c.has('RUN_FINISHED') and c.eof, c.records)
            else:
                check(not c.task.done() and not c.has('RUN_FINISHED') and not c.has('RUN_ERROR'), c.records)
                if args.mode == 'wake':
                    check(c.updated == [attached_seq], c.updated)
        p = await reads_phase(label+'-retained', r0, r1)
        p['sse_connections_alive'] = sum(not c.task.done() for c in batch)
        return batch

    async def detach(label, batch):
        begin = now()
        await A.gather(*(c.close() for c in batch))
        await A.sleep(.75)
        near = now()
        await reads_phase(label+'-post-disconnect', begin, near)
        await A.sleep(args.reap_sec)
        # Sampler thread can be descheduled during actor reap. Wait for a real
        # sample in this phase rather than borrowing a sample from an older phase.
        begin = now()
        await until(lambda: any(int(line.split(',')[0]) >= begin
                                for line in (root/'heap.csv').read_text().splitlines()),
                    10, 'post-reap heap sample')
        await A.sleep(.1)
        await reads_phase(label+'-post-reap', begin, now())

    try:
        proc = start('nats', [str(args.nats), '-js', '-a', '127.0.0.1', '-p', '-1', '-sd', str(root/'store'),
                              '--ports_file_dir', str(root/'ports')], {'PATH': os.getenv('PATH', '/usr/bin:/bin')})
        nats_pid = proc.pid
        ports_file = await until(lambda: next((p for p in (root/'ports').glob('*.ports') if p.stat().st_size), None),
                                 20, 'NATS ports file')
        port_data = json.loads(ports_file.read_text())
        cluster_port = int(port_data['nats'][0].rsplit(':', 1)[-1])
        nats = await Nats.connect(cluster_port, 'driver')
        nt.append(nats)
        mock = Mock()
        mock_server = await A.start_server(mock.handler, '127.0.0.1', 0)
        mock_port = mock_server.sockets[0].getsockname()[1]
        env = build_config(root, cluster_port, mock_port)
        if args.refresh == 'worker-compact':
            check(args.mode == 'local', 'worker-compact requires local mode')
            (root/'config/agents/allowed.md').write_text(
                '---\nmodel: mock:test\nrole: assistant\nstream: true\n'
                'compaction_agent: baseline_summary\ncompress_threshold: 150000\n---\nTest agent.\n')
            (root/'config/agents/baseline_summary.md').write_text(
                '---\nmodel: mock:test\nrole: assistant\nstream: false\n---\n3251-mock-summary-system\n')
        server_env = env | {'RUST_LOG': 'debug', 'LD_PRELOAD': str(args.heap.resolve()), 'HARNX_BASELINE_HEAP_CSV': str(root/'heap.csv')}
        proc = start('http', [str(args.server), '--addr', '127.0.0.1:0', '--user-id-source', 'x-user',
                              '--web-assets', str(root/'assets'), '--drain-timeout-seconds', '0'], server_env)
        port = int((await until(lambda: read_binding(root/'http.log', proc, r'^Web UI:\s*http://127\.0\.0\.1:(\d+)'),
                                60, 'HTTP bind'))[1])
        summary.update(client_pid=os.getpid(), http_pid=proc.pid, nats_pid=nats_pid, http_port=port, nats_port=cluster_port)
        agent = 'allowed@remote' if args.mode == 'remote' else 'allowed'
        sid = await A.to_thread(http_create, port, agent)
        path = f'/v1/agents/{agent}/sessions/{sid}'
        seed = Seed(nats, args.turns, args.width)
        await seed.prepare(sid)
        prompt = None
        if args.mode == 'remote':
            prompt = await seed.message('user', 'pending-3251', '3251-pending-prompt')
        summary.update(session_id=sid, stream=seed.stream, seed_sha256=seed.digest.hexdigest(),
                       seed_rows=seed.seq, seed_payload_bytes=seed.bytes, path=path)

        def observed(subject, body):
            check(subject == seed.raw_get, subject)
            requests.append((now(), json.loads(body)))

        tap = await Nats.connect(cluster_port, 'tap', observed)
        nt.append(tap)
        await tap.sub(seed.raw_get)
        result = await nats.rpc(seed.raw_get, encode({'seq': 1}))
        check(result['message']['seq'] == 1, 'positive control GET failed')
        await tap.flush()
        check(len(requests) == 1 and requests[0][1].get('seq') == 1, f'positive control tap failed: {requests}')
        requests.clear()
        summary['positive_control_reads'] = 1
        sampler = Sample(root, proc.pid, port, clients)
        if args.mode == 'local':
            worker = start('worker', [str(args.worker), '--cluster', 'default', '--worker-id', 'baseline-3251', '--manage-servers'], env)
            summary['worker_pid'] = worker.pid
            starter = SSE(port, path, 'local', str(uuid.uuid5(uuid.NAMESPACE_OID, '3251-starter')), False)
            all_clients.append(starter)
            start_ns = now()
            await starter.send(prompt='3251-local-start')
            def model_arrived():
                check(worker.poll() is None, (root/'worker.log').read_text()[-5000:])
                if starter.task.done():
                    starter.task.result()
                    raise RuntimeError(f'prompted stream stopped before model request: {starter.records}')
                return mock.requested.is_set()
            await until(model_arrived, 180, 'real worker reached mock model gate')
            check(mock.requests[0]['request_has_marker'], mock.requests)
            await starter.wait(lambda: starter.has('RUN_STARTED'), 'prompted RUN_STARTED')
            check(not starter.snapshots and not starter.has('RUN_ERROR'), starter.records)
            info = await nats.rpc(f'$JS.API.STREAM.INFO.{seed.stream}', b'{}')
            attached_seq = info['state']['last_seq']
            check(attached_seq > seed.seq, info['state'])
            await reads_phase('local-prompted-setup', start_ns, now())
        else:
            attached_seq = seed.seq
        begin = now()
        await A.sleep(1)
        await reads_phase('pre-attach', begin, now())
        live = await attach('attach', args.clients, args.reader == 'stalled', attached_seq)
        if args.reconnect:
            await detach('attach', live)
            live = await attach('reconnect', args.clients, args.reader == 'stalled', attached_seq)
        if args.mode == 'wake':
            t0 = now()
            newer = await seed.message('assistant', 'wake-update', 'wake-up-only follow', fence_token=1)
            await seed.adv(newer, {'Model': {'MessageChunk': {'blocks': [{'Text': 'advanced'}]}}})
            await A.gather(*(c.wait(lambda c=c: newer in c.updated, 'advanced durable wake') for c in live))
            await A.sleep(.3)
            for c in live:
                check(c.updated == [attached_seq, newer] and not c.task.done(), c.records)
            await reads_phase('wake-follow', t0, now())
        if args.refresh == 'compact':
            check(args.mode == 'remote', 'external compaction fixture only supports remote')
            for c in live:
                if c.stalled:
                    c.gate()
            t0 = now()
            # Compact before the active prompt, keeping that prompt with identical row ID/content.
            await seed.append({'type': 'compress', 'prompt': '3251-compaction-summary'})
            cut = await seed.message('user', 'pending-3251', '3251-pending-prompt')
            await seed.adv(cut, {'Session': {'CompactingCompleted': {'compaction_id': '3251-refresh',
                                                    'outcome': {'status': 'compacted'}}}})
            if args.reader == 'stalled':
                await A.sleep(args.stall_sec)
                for c in live:
                    c.ungate()
            await A.gather(*(c.wait(lambda c=c: any(x['has_compaction'] for x in c.snapshots[1:]),
                                     'compaction snapshot') for c in live))
            refresh_ready = max(c.snapshots[-1]['ns'] for c in live)
            await A.sleep(.1)
            p = await reads_phase('compaction', t0, now())
            p['ready_ms'] = (refresh_ready-t0)/1e6
            t1 = now()
            await A.sleep(args.retain_sec)
            check(all(not c.task.done() and not c.has('RUN_ERROR') for c in live), 'compaction follower terminated')
            await reads_phase('compaction-retained', t1, now())
        if args.refresh == 'worker-compact':
            t0 = now()
            mock.release.set()
            await A.wait_for(mock.compaction_requested.wait(), 30)
            await reads_phase('worker-compact-prepare', t0, now())
            for c in live:
                if c.stalled:
                    c.gate()
            t0 = now()
            mock.compaction_release.set()
            if args.reader == 'stalled':
                await A.sleep(args.stall_sec)
                for c in live:
                    c.ungate()
            await A.gather(*(c.wait(lambda c=c: c.has('RUN_FINISHED') or c.has('RUN_ERROR'), 'terminal', 30)
                             for c in live))
            for c in live:
                check(not c.has('RUN_ERROR') and c.has('session_compacting_completed') and len(c.snapshots) > 1,
                      c.records)
            refresh_ready = max(c.snapshots[-1]['ns'] for c in live)
            await A.sleep(.1)
            p = await reads_phase('worker-compaction-and-settlement', t0, now())
            p['ready_ms'] = (refresh_ready-t0)/1e6
            terminal = max(next(x['ns'] for x in c.records if x['tag']=='RUN_FINISHED') for c in live)
            p['terminal_ms'] = (terminal-t0)/1e6
        if args.refresh == 'complete':
            for c in live:
                if c.stalled:
                    c.gate()
            t0 = now()
            if args.mode == 'remote':
                await seed.message('assistant', 'settled-3251', '3251-completion-reply', fence_token=1)
                await seed.append({'type': 'turn_end', 'through_seq': prompt, 'fence_token': 1})
            else:
                check(args.mode == 'local', 'complete needs remote/local')
                mock.release.set()
            if args.reader == 'stalled':
                await A.sleep(args.stall_sec)
                for c in live:
                    c.ungate()
            await A.gather(*(c.wait(lambda c=c: c.has('RUN_FINISHED') or c.has('RUN_ERROR'), 'terminal') for c in live))
            for c in live:
                check(c.has('RUN_FINISHED') and not c.has('RUN_ERROR'), c.records)
                if args.mode == 'remote':
                    check(any(x['has_completion'] for x in c.snapshots[1:]), c.records)
            complete_ready = max(next(x['ns'] for x in c.records if x['tag']=='RUN_FINISHED') for c in live)
            await A.sleep(.1)
            p = await reads_phase('completion', t0, now())
            p['ready_ms'] = (complete_ready-t0)/1e6
        await detach('final', live)
        if args.mode == 'local':
            summary['mock_requests'] = mock.requests
        if args.refresh == 'worker-compact':
            # Audit persisted marker after timed phases; don't count deliberate verification reads.
            await tap.flush()
            audit_start = len(requests)
            info = await nats.rpc(f'$JS.API.STREAM.INFO.{seed.stream}', b'{}')
            seqs = []
            for seq in range(attached_seq+1, info['state']['last_seq']+1):
                raw = await nats.rpc(seed.raw_get, encode({'seq': seq}))
                payload = base64.b64decode(raw['message']['data'])
                if b'type: compress\n' in payload and b'3251-compaction-summary' in payload:
                    seqs.append(seq)
            await tap.flush()
            check(len(seqs) == 1, ('durable compaction marker', seqs))
            summary['worker_durable_compaction_seq'] = seqs[0]
            summary['postmeasurement_audit_raw_gets'] = len(requests)-audit_start
        for c in all_clients:
            c.validate_snapshots()
        from resources import summarize
        summary['observer_resources'] = summarize(root/'http.log', args.require_resources and args.mode != 'wake')
        if args.require_resources and args.mode == 'wake':
            check(all(p['raw_get_requests'] == 0 for p in phases),
                  'wake observer fetched transcript payloads')
        summary['status'] = 'passed'
    finally:
        if sampler:
            await sampler.close()
        if mock_server:
            mock.release.set()
            mock.compaction_release.set()
            mock_server.close()
            await mock_server.wait_closed()
        for child in reversed(children):
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
        for child in reversed(children):
            try:
                await A.to_thread(child.wait, 5)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                await A.to_thread(child.wait)
        # Persist evidence on both pass and failure.
        summary['sse'] = [c.records for c in all_clients]
        (root/'summary.json').write_text(json.dumps(summary, indent=2)+'\n')
        (root/'raw-get.csv').write_text('ns,seq\n' + ''.join(f'{t},{q.get("seq","")}\n' for t, q in requests))
        (root/'raw-get.ndjson').write_bytes(b''.join(encode({'ns': t, 'query': q}) + b'\n' for t, q in requests))
        for c in all_clients:
            with contextlib.suppress(Exception):
                await c.close()
        for c in nt:
            with contextlib.suppress(Exception):
                await c.close()
        # Recreate exact content from generator; do not accumulate bulky transient broker files.
        if not args.keep_store:
            shutil.rmtree(root/'store', ignore_errors=True)
    return summary


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--server', type=Path, required=True)
    ap.add_argument('--worker', type=Path, required=True)
    ap.add_argument('--nats', type=Path, required=True)
    ap.add_argument('--heap', type=Path, required=True)
    ap.add_argument('--require-resources', action='store_true')
    ap.add_argument('--out', type=Path, required=True)
    ap.add_argument('--mode', choices=['wake', 'idle', 'local', 'remote'], required=True)
    ap.add_argument('--turns', type=int, default=16)
    ap.add_argument('--width', type=int, default=262144)
    ap.add_argument('--clients', type=int, default=1)
    ap.add_argument('--reader', choices=['normal', 'stalled'], default='normal')
    ap.add_argument('--stall-sec', type=float, default=2.0)
    ap.add_argument('--retain-sec', type=float, default=2.0)
    ap.add_argument('--reap-sec', type=float, default=6.0)
    ap.add_argument('--reconnect', action='store_true')
    ap.add_argument('--refresh', choices=['none', 'compact', 'complete', 'worker-compact'], default='none')
    ap.add_argument('--keep-store', action='store_true')
    args = ap.parse_args()
    check(args.turns >= 1 and 1 <= args.width <= 300000 and args.clients >= 1, 'invalid fixture sizes')
    for name in ('server', 'worker', 'nats', 'heap'):
        setattr(args, name, getattr(args, name).resolve())
    result = A.run(scenario(args))
    for phase in result['phases']:
        print('{name:25} {ms:8.1f} ms reads={raw_get_requests:5} rss_peak={rss_peak_bytes:12} '
              'rss_med={rss_median_bytes:12} heap_peak={heap_peak_bytes:12} heap_med={heap_median_bytes:12}'.format(**phase))
    print(args.out / 'summary.json')


if __name__ == '__main__':
    main()
