// Outside-in contract test for the POS v3 live hub (push mode).
//
// It only speaks HTTP to HUB_URL, so the same file runs against the Node reference hub
// (contract/hub/reference/server.mjs) and against Flow's compat routes. The reference defines the contract.
//
// Env: HUB_URL, HUB_SECRET (>= 32 chars), HUB_ORIGIN (an allowed origin), HUB_MAX_PER_IP, HUB_MAX_CLIENTS
//      (the caps the server under test was started with), HUB_SLOW=1 (include the heartbeat wait),
//      HUB_INSECURE=1 (accept a self-signed https certificate).
import { describe, it, beforeEach, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import https from 'node:https';
import { createHmac, randomBytes } from 'node:crypto';

// ---------------------------------------------------------------- settings
function need(name) {
    const v = process.env[name];
    if (!v) { throw new Error(`contract.test: set ${name} (see contract/hub/README.md)`); }
    return v;
}
const HUB_URL = new URL(need('HUB_URL'));
const SECRET = need('HUB_SECRET');
if (SECRET.length < 32) { throw new Error('contract.test: HUB_SECRET must be at least 32 characters'); }
const ORIGIN = need('HUB_ORIGIN');
const MAX_PER_IP = Number(need('HUB_MAX_PER_IP'));
const MAX_CLIENTS = Number(need('HUB_MAX_CLIENTS'));
const SLOW = process.env.HUB_SLOW === '1';
const BAD_ORIGIN = 'https://not-allowed.invalid';
const MAX_PER_PERSON = 8;
const KEEP_EVENTS = 2000;
const MAX_PUSH_BYTES = 2 * 1024 * 1024;

// ---------------------------------------------------------------- helpers
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const lib = HUB_URL.protocol === 'https:' ? https : http;
const slug = () => 'ct-' + randomBytes(5).toString('hex');
const nowS = () => Math.floor(Date.now() / 1000);
const b64url = (buf) => Buffer.from(buf).toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

function reqOptions(method, path, headers) {
    return {
        protocol: HUB_URL.protocol,
        hostname: HUB_URL.hostname,
        port: HUB_URL.port || (HUB_URL.protocol === 'https:' ? 443 : 80),
        method,
        path,
        headers,
        agent: false,
        rejectUnauthorized: process.env.HUB_INSECURE !== '1',
    };
}

/** One plain request: {status, headers, body (Buffer), text}. */
function request(method, path, { headers = {}, body } = {}) {
    return new Promise((resolve, reject) => {
        const h = { ...headers };
        if (body !== undefined) { h['content-length'] = Buffer.byteLength(body); }
        const req = lib.request(reqOptions(method, path, h), (res) => {
            const chunks = [];
            res.on('data', (c) => chunks.push(c));
            res.on('end', () => {
                const buf = Buffer.concat(chunks);
                resolve({ status: res.statusCode, headers: res.headers, body: buf, text: buf.toString('utf8') });
            });
            res.on('error', reject);
        });
        req.on('error', reject);
        if (body !== undefined) { req.write(body); }
        req.end();
    });
}

const hmacHex = (data, secret = SECRET) => createHmac('sha256', secret).update(data).digest('hex');

/** X-Live-Time + X-Live-Signature for a body (a push, or the literal "status"). */
function signed(body, { time = nowS(), secret = SECRET } = {}) {
    const t = String(time);
    return { 'x-live-time': t, 'x-live-signature': createHmac('sha256', secret).update(`${t}.`).update(body).digest('hex') };
}

const pushRaw = (body, headers) => request('POST', '/push', { headers: { 'content-type': 'application/json', ...(headers ?? signed(body)) }, body });
const pushRows = (shop, rows) => pushRaw(JSON.stringify({ shops: { [shop]: rows } }));
const row = (id, person, type = 'evt', payload = {}) => ({ id, person, type, payload });

const health = async () => JSON.parse((await request('GET', '/health')).text);
const statusReq = (headers) => request('GET', '/status', { headers: headers ?? signed('status') });
async function status() {
    const r = await statusReq();
    assert.equal(r.status, 200, 'signed /status');
    return JSON.parse(r.text);
}

/** A ticket from its (already encoded) first part, signed. */
const rawTicket = (first, secret = SECRET) => `${first}.${b64url(createHmac('sha256', secret).update(first).digest())}`;
const ticketFor = (obj, secret = SECRET) => rawTicket(b64url(JSON.stringify(obj)), secret);
const ticket = (s, p, e = nowS() + 300) => ticketFor({ s, p, e });

// ---------------------------------------------------------------- SSE reader
const RETRY = 'retry: 3000\n\n';
const OPEN = [];

/** A raw SSE connection. Keeps every byte received; `close()` ends the line. */
function connect(path, headers = {}) {
    // a screen's EventSource asks to keep the line alive (HTTP/1.1); agent:false alone would send "Connection: close",
    // which no browser line does and which servers may echo back
    const h = { connection: 'keep-alive', ...headers };
    return new Promise((resolve, reject) => {
        let got = false;
        const req = lib.request(reqOptions('GET', path, h), (res) => {
            got = true;
            const s = {
                status: res.statusCode,
                headers: res.headers,
                raw: Buffer.alloc(0),
                ended: false,
                waiters: new Set(),
                text: () => s.raw.toString('utf8'),
                /** wait until pred(text) is true (or the line ended) */
                async waitFor(pred, ms = 5000) {
                    const deadline = Date.now() + ms;
                    while (!pred(s.text())) {
                        if (Date.now() > deadline) { throw new Error(`timed out; received so far: ${JSON.stringify(s.text())}`); }
                        await new Promise((r) => { const w = () => { clearTimeout(t); s.waiters.delete(w); r(); }; const t = setTimeout(w, 50); s.waiters.add(w); });
                    }
                    return s.text();
                },
                waitFrames: (n, ms) => s.waitFor((t) => frames(t).length >= n, ms),
                frames: () => frames(s.text()),
                async close() {
                    if (s.ended) { return; }
                    const done = new Promise((r) => { res.once('close', r); });
                    req.destroy();
                    await Promise.race([done, sleep(1000)]);
                },
            };
            res.on('data', (c) => { s.raw = Buffer.concat([s.raw, c]); for (const w of [...s.waiters]) { w(); } });
            res.on('end', () => { s.ended = true; });
            res.on('close', () => { s.ended = true; });
            res.on('error', () => {});
            req.on('error', () => {});
            OPEN.push(s);
            resolve(s);
        });
        req.on('error', (e) => { if (!got) { reject(e); } });
        req.end();
    });
}

/** The complete frames after the leading retry line (heartbeats included), each with its exact bytes. */
function frames(text) {
    const body = text.startsWith(RETRY) ? text.slice(RETRY.length) : text;
    const parts = body.split('\n\n');
    parts.pop();
    return parts.map((p) => {
        const raw = `${p}\n\n`;
        const m = /^id: (.*)\nevent: (.*)\ndata: (.*)$/s.exec(p);
        return m ? { raw, id: m[1], event: m[2], data: m[3] } : { raw, id: null, event: null, data: null };
    });
}

function streamPath(t, after) {
    let p = `/stream?t=${encodeURIComponent(t)}`;
    if (after !== undefined) { p += `&after=${encodeURIComponent(after)}`; }
    return p;
}

/** Open a line for (shop, person). Options: after, lastEventId, origin, ticket (override). */
function open(shop, person, { after, lastEventId, origin, ticket: t } = {}) {
    const headers = {};
    if (origin) { headers.origin = origin; }
    if (lastEventId !== undefined) { headers['last-event-id'] = String(lastEventId); }
    return connect(streamPath(t ?? ticket(shop, person), after), headers);
}

/** Open and expect a 200 line. */
async function openOk(shop, person, opts) {
    const s = await open(shop, person, opts);
    assert.equal(s.status, 200, `stream for ${shop}/${person}`);
    await s.waitFor((t) => t.startsWith(RETRY));
    return s;
}

async function closeAll() {
    while (OPEN.length) { await OPEN.pop().close(); }
}

function lifecycle() {
    let base = 0;
    beforeEach(async () => { base = (await health()).clients; });
    afterEach(async () => {
        await closeAll();
        for (let i = 0; i < 100; i++) {
            if ((await health()).clients <= base) { return; }
            await sleep(50);
        }
        assert.fail('the hub did not release the closed lines');
    });
}

const isIso = (s) => typeof s === 'string' && !Number.isNaN(Date.parse(s)) && new Date(s).toISOString() === s;
const isNum = (n) => typeof n === 'number' && Number.isFinite(n);
const numOrNull = (n) => n === null || isNum(n);

function assertCommon(r, label = '') {
    assert.equal(r.headers['x-content-type-options'], 'nosniff', `nosniff ${label}`);
}

// ================================================================ routing
describe('routing', () => {
    it('answers every response with X-Content-Type-Options: nosniff, 404 for unknown paths', async () => {
        for (const [m, p] of [['GET', '/'], ['GET', '/nope'], ['GET', '/health/'], ['GET', '/healthz'], ['GET', '/stream/'], ['GET', '/push/']]) {
            const r = await request(m, p);
            assert.equal(r.status, 404, `${m} ${p}`);
            assert.equal(r.body.length, 0, `${m} ${p} body`);
            assertCommon(r, `${m} ${p}`);
        }
    });
    it('GET /push, POST /stream, POST /status and other wrong methods are 404', async () => {
        const body = '{"shops":{}}';
        assert.equal((await request('GET', '/push')).status, 404);
        assert.equal((await request('GET', '/push', { headers: signed('') })).status, 404);
        assert.equal((await request('PUT', '/push', { headers: signed(body), body })).status, 404);
        assert.equal((await request('POST', '/stream', { headers: {}, body: '' })).status, 404);
        assert.equal((await request('POST', `/stream?t=${encodeURIComponent(ticket(slug(), 1))}`, { body: '' })).status, 404);
        assert.equal((await request('OPTIONS', `/stream?t=${encodeURIComponent(ticket(slug(), 1))}`)).status, 404);
        assert.equal((await request('POST', '/status', { headers: signed('status'), body: 'status' })).status, 404);
        const r = await request('POST', '/stream', { body: '' });
        assertCommon(r, 'POST /stream');
    });
});

// ================================================================ health
describe('/health', () => {
    it('GET: 200, no-store, JSON with exactly ok, source, clients, shops, up in that order', async () => {
        const r = await request('GET', '/health');
        assert.equal(r.status, 200);
        assertCommon(r);
        assert.equal(r.headers['cache-control'], 'no-store');
        assert.equal(r.headers['content-type'], 'application/json');
        assert.match(r.text, /^\{"ok":true,"source":"push","clients":\d+,"shops":\d+,"up":\d+\}$/);
        const j = JSON.parse(r.text);
        assert.deepEqual(Object.keys(j), ['ok', 'source', 'clients', 'shops', 'up']);
        assert.equal(j.ok, true);
        assert.equal(j.source, 'push');
        for (const k of ['clients', 'shops', 'up']) { assert.ok(Number.isInteger(j[k]) && j[k] >= 0, k); }
    });
    it('answers any method and ignores the query string', async () => {
        for (const m of ['POST', 'PUT', 'DELETE', 'PATCH', 'OPTIONS']) {
            const r = await request(m, '/health?x=1', m === 'POST' || m === 'PUT' || m === 'PATCH' ? { body: 'x' } : {});
            assert.equal(r.status, 200, m);
            assert.equal(r.headers['cache-control'], 'no-store', m);
            assert.equal(JSON.parse(r.text).ok, true, m);
        }
        const h = await request('HEAD', '/health');
        assert.equal(h.status, 200);
        assert.equal(h.headers['cache-control'], 'no-store');
        assert.equal(h.body.length, 0);
    });
    describe('counts', () => {
        lifecycle();
        it('clients counts open lines, shops counts known shops', async () => {
            const before = await health();
            const shop = slug();
            await openOk(shop, 1);
            await openOk(shop, 2);
            const after = await health();
            assert.equal(after.clients, before.clients + 2);
            assert.equal(after.shops, before.shops + 1);
        });
    });
});

// ================================================================ push
describe('/push', () => {
    it('200 {"ok":true,"taken":N}: exact JSON body and content type', async () => {
        const shop = slug();
        const r = await pushRows(shop, [row(1, 7), row(2, 7)]);
        assert.equal(r.status, 200);
        assertCommon(r);
        assert.equal(r.headers['content-type'], 'application/json');
        assert.equal(r.text, '{"ok":true,"taken":2}');
        assert.equal((await pushRows(shop, [])).text, '{"ok":true,"taken":0}');
    });

    describe('signature', () => {
        const body = '{"shops":{}}';
        const t0 = () => nowS();
        const cases = [
            ['no headers', () => ({})],
            ['no signature', () => ({ 'x-live-time': String(t0()) })],
            ['no time', () => ({ 'x-live-signature': signed(body)['x-live-signature'] })],
            ['wrong secret', () => signed(body, { secret: 'x'.repeat(40) })],
            ['signature of another body', () => signed('{"shops":{"a":[]}}')],
            ['time changed after signing', () => ({ 'x-live-time': String(t0() + 1), 'x-live-signature': signed(body, { time: t0() })['x-live-signature'] })],
            ['signature without the time prefix', () => ({ 'x-live-time': String(t0()), 'x-live-signature': hmacHex(body) })],
            ['upper-case hex', () => { const h = signed(body); h['x-live-signature'] = h['x-live-signature'].toUpperCase(); return h; }],
            ['short signature', () => { const h = signed(body); h['x-live-signature'] = h['x-live-signature'].slice(0, 32); return h; }],
            ['time 130 s in the past', () => signed(body, { time: t0() - 130 })],
            ['time 130 s in the future', () => signed(body, { time: t0() + 130 })],
            ['time not a number', () => signed(body, { time: 'abc' })],
            ['time empty (0)', () => signed(body, { time: '' })],
        ];
        for (const [name, mk] of cases) {
            it(`401 for ${name}, counted as a bad push`, async () => {
                const before = (await status()).counts;
                const r = await pushRaw(body, mk());
                assert.equal(r.status, 401);
                assert.equal(r.body.length, 0);
                assertCommon(r);
                const after = (await status()).counts;
                assert.equal(after.badPushes, before.badPushes + 1);
                assert.equal(after.pushes, before.pushes);
            });
        }
        it('accepts a time within the skew (past, future) and a fractional time', async () => {
            for (const time of [t0() - 100, t0() + 100, `${t0()}.5`]) {
                const r = await pushRaw(body, signed(body, { time }));
                assert.equal(r.status, 200, String(time));
            }
        });
        it('the signature covers the raw bytes (whitespace matters)', async () => {
            const a = '{"shops":{}}';
            const h = signed(a);
            assert.equal((await pushRaw(a + ' ', h)).status, 401);
            assert.equal((await pushRaw(a, h)).status, 200);
        });
    });

    describe('body', () => {
        it('413 above 2 MiB, before the signature is looked at', async () => {
            const body = Buffer.alloc(MAX_PUSH_BYTES + 1, 0x20);
            const r = await pushRaw(body, {}).catch((e) => ({ error: e }));
            // the hub answers 413 and then drops the connection; a client may see the reset before the answer
            if (r.error) {
                assert.match(String(r.error.code), /ECONNRESET|EPIPE/, 'only a reset is an acceptable alternative');
            } else {
                assert.equal(r.status, 413);
                assertCommon(r);
            }
            // and the hub is still alive
            assert.equal((await request('GET', '/health')).status, 200);
        });
        it('a body of exactly 2 MiB (signed) is taken', async () => {
            const head = '{"shops":{}}';
            const body = head + ' '.repeat(MAX_PUSH_BYTES - head.length);
            assert.equal(Buffer.byteLength(body), MAX_PUSH_BYTES);
            const r = await pushRaw(body);
            assert.equal(r.status, 200);
            assert.equal(r.text, '{"ok":true,"taken":0}');
        });
        it('400 for signed bad JSON (also empty), and it counts neither as push nor as bad push', async () => {
            const before = (await status()).counts;
            for (const body of ['{nope', '', '{"shops":', 'undefined']) {
                const r = await pushRaw(body);
                assert.equal(r.status, 400, JSON.stringify(body));
                assert.equal(r.body.length, 0);
                assertCommon(r);
            }
            const after = (await status()).counts;
            assert.equal(after.pushes, before.pushes);
            assert.equal(after.badPushes, before.badPushes);
        });
        it('the signature check comes before the JSON check: unsigned bad JSON is 401', async () => {
            assert.equal((await pushRaw('{nope', {})).status, 401);
        });
        it('JSON that is not a {shops:{...}} object is a 200 with taken 0', async () => {
            for (const body of ['null', '[]', '5', '0', '"x"', '{}', '{"shops":null}', '{"shops":[]}', '{"shops":"x"}', '{"shops":5}']) {
                const r = await pushRaw(body);
                assert.equal(r.status, 200, body);
                assert.equal(r.text, '{"ok":true,"taken":0}', body);
            }
        });
    });

    describe('what is taken', () => {
        lifecycle();
        it('counts only rows with an integer id above the shop last id and an integer person (Number coercion)', async () => {
            const shop = slug();
            const line = await openOk(shop, 7);
            const rows = [
                row(1, 7),            // taken
                row('2', '7'),        // taken: numeric strings coerce
                row(2.5, 7),          // id not an integer
                row(3, 7.5),          // person not an integer
                row(0, 7),            // not above the last id (0)
                row(-1, 7),           // not above
                row(2, 7),            // not above (last is 2)
                row(10, 7),           // taken
                row(5, 7),            // not above (last is 10): ids must keep rising within a push
                row('abc', 7),        // NaN
                { person: 7, type: 'evt', payload: {} },        // no id
                { id: 11, type: 'evt', payload: {} },           // no person
                row(11, 'abc'),       // person NaN
                row(12, 7),           // taken
            ];
            const r = await pushRows(shop, rows);
            assert.equal(r.text, '{"ok":true,"taken":4}');
            await line.waitFrames(4);
            assert.deepEqual(line.frames().map((f) => f.id), ['1', '2', '10', '12']);
            const st = (await status()).shops[shop];
            assert.equal(st.lastEvent, 12);
            assert.equal(st.buffered, 4);
            // a second push of old ids takes nothing
            assert.equal((await pushRows(shop, [row(12, 7), row(3, 7)])).text, '{"ok":true,"taken":0}');
            assert.equal((await pushRows(shop, [row(13, 7)])).text, '{"ok":true,"taken":1}');
        });

        it('skips invalid slugs and non-array shop values; valid ones in the same push are taken', async () => {
            const good = slug();
            const long64 = 'a'.repeat(64);
            const goodChars = 'ok_slug-' + randomBytes(3).toString('hex');
            const bodyObj = {
                shops: {
                    [good]: [row(1, 1)],
                    'Bad Slug': [row(1, 1)],
                    UPPER: [row(1, 1)],
                    '': [row(1, 1)],
                    ['a'.repeat(65)]: [row(1, 1)],
                    'with.dot': [row(1, 1)],
                    'with/slash': [row(1, 1)],
                    [long64]: [row(1, 1)],
                    [goodChars]: [row(1, 1), row(2, 1)],
                    notarray: row(1, 1),
                    str: 'abc',
                    num: 5,
                    nul: null,
                },
            };
            const r = await pushRaw(JSON.stringify(bodyObj));
            assert.equal(r.text, '{"ok":true,"taken":4}');
            const shops = (await status()).shops;
            assert.ok(shops[good]);
            assert.ok(shops[long64]);
            assert.ok(shops[goodChars]);
            for (const bad of ['Bad Slug', 'UPPER', '', 'a'.repeat(65), 'with.dot', 'with/slash', 'notarray', 'str', 'num', 'nul']) {
                assert.ok(!(bad in shops), `shop ${JSON.stringify(bad)} must not exist`);
            }
        });

        it('a valid slug with an empty row list still creates the shop; its last event stays 0', async () => {
            const shop = slug();
            await pushRaw(JSON.stringify({ shops: { [shop]: [] } }));
            const st = (await status()).shops[shop];
            assert.deepEqual(st, { lines: 0, people: 0, buffered: 0, lastEvent: 0, lastAt: null });
        });

        it('several shops in one push are each taken', async () => {
            const a = slug(); const b = slug();
            const la = await openOk(a, 1); const lb = await openOk(b, 1);
            const r = await pushRaw(JSON.stringify({ shops: { [a]: [row(1, 1)], [b]: [row(5, 1), row(6, 1)] } }));
            assert.equal(r.text, '{"ok":true,"taken":3}');
            await la.waitFrames(1); await lb.waitFrames(2);
            assert.deepEqual(la.frames().map((f) => f.id), ['1']);
            assert.deepEqual(lb.frames().map((f) => f.id), ['5', '6']);
        });
    });

    describe('counters', () => {
        it('pushes, taken, lastPushAt move with good pushes', async () => {
            const before = (await status()).counts;
            const shop = slug();
            await pushRows(shop, [row(1, 1), row(2, 1), row(3, 1)]);
            await pushRows(shop, []);
            const after = (await status()).counts;
            assert.equal(after.pushes, before.pushes + 2);
            assert.equal(after.taken, before.taken + 3);
            assert.equal(after.badPushes, before.badPushes);
            assert.ok(isIso(after.lastPushAt));
        });
    });

    describe('quirks of the reference (kept on purpose)', () => {
        lifecycle();
        it('person null, "" or [] coerces to 0: counted as taken though no ticket can hold person 0', async () => {
            const shop = slug();
            assert.equal((await pushRows(shop, [row(1, null), row(2, ''), row(3, [])])).text, '{"ok":true,"taken":3}');
        });
        it('id true coerces to 1; id "1e2" to 100 and " 7 " to 7 are integers', async () => {
            const shop = slug();
            const line = await openOk(shop, 7);
            assert.equal((await pushRows(shop, [row(true, 7), row(' 7 ', 7), row('1e2', 7)])).text, '{"ok":true,"taken":3}');
            await line.waitFrames(3);
            assert.deepEqual(line.frames().map((f) => f.id), ['1', '7', '100']);
        });
    });
});

// ================================================================ stream: origin and ticket
describe('/stream origin and ticket', () => {
    lifecycle();

    it('no Origin: allowed, no Access-Control-Allow-Origin, no Vary', async () => {
        const s = await openOk(slug(), 1);
        assert.equal(s.headers['access-control-allow-origin'], undefined);
        assert.equal(s.headers.vary, undefined);
    });
    it('allowed Origin: echoed in Access-Control-Allow-Origin, with Vary: Origin', async () => {
        const s = await openOk(slug(), 1, { origin: ORIGIN });
        assert.equal(s.headers['access-control-allow-origin'], ORIGIN);
        assert.equal(s.headers.vary, 'Origin');
    });
    it('another Origin: 403 with no body, no CORS headers, not counted as a refused ticket', async () => {
        const before = (await status()).counts;
        for (const origin of [BAD_ORIGIN, ORIGIN + '/', ORIGIN.toUpperCase() === ORIGIN ? ORIGIN.toLowerCase() + 'x' : ORIGIN.toUpperCase(), 'null']) {
            const s = await open(slug(), 1, { origin });
            assert.equal(s.status, 403, origin);
            assert.equal(s.headers['access-control-allow-origin'], undefined);
            assert.equal(s.headers['x-content-type-options'], 'nosniff');
            assert.equal(s.raw.length, 0);
        }
        const after = (await status()).counts;
        assert.equal(after.refusedTicket, before.refusedTicket);
        assert.equal(after.opened, before.opened);
    });
    it('the origin is checked before the ticket: bad Origin and bad ticket is 403', async () => {
        const s = await open('x', 1, { origin: BAD_ORIGIN, ticket: 'garbage' });
        assert.equal(s.status, 403);
    });
    it('an allowed Origin still gets its CORS headers on a 401', async () => {
        const s = await open('x', 1, { origin: ORIGIN, ticket: 'garbage' });
        assert.equal(s.status, 401);
        assert.equal(s.headers['access-control-allow-origin'], ORIGIN);
        assert.equal(s.headers.vary, 'Origin');
    });

    const good = () => ({ s: slug(), p: 7, e: nowS() + 300 });
    const sign = (o) => ticketFor(o);
    const cases = [
        ['missing ticket', null],
        ['empty ticket', ''],
        ['over 512 characters', 'a'.repeat(513)],
        ['no dot', 'abcdef'],
        ['dot only', '.'],
        ['empty signature', () => `${b64url(JSON.stringify(good()))}.`],
        ['bad signature (other secret)', () => ticketFor(good(), 'y'.repeat(40))],
        ['tampered first part', () => { const t = sign(good()); return 'A' + t.slice(1); }],
        ['expired', () => sign({ ...good(), e: nowS() - 5 })],
        ['expiry missing', () => { const o = good(); delete o.e; return sign(o); }],
        ['expiry a string', () => sign({ ...good(), e: String(nowS() + 300) })],
        ['expiry null', () => sign({ ...good(), e: null })],
        ['slug missing', () => { const o = good(); delete o.s; return sign(o); }],
        ['slug not a string', () => sign({ ...good(), s: 5 })],
        ['slug upper-case', () => sign({ ...good(), s: 'ABC' })],
        ['slug empty', () => sign({ ...good(), s: '' })],
        ['slug 65 characters', () => sign({ ...good(), s: 'a'.repeat(65) })],
        ['slug with a space', () => sign({ ...good(), s: 'a b' })],
        ['person 0', () => sign({ ...good(), p: 0 })],
        ['person negative', () => sign({ ...good(), p: -3 })],
        ['person fractional', () => sign({ ...good(), p: 1.5 })],
        ['person a string', () => sign({ ...good(), p: '7' })],
        ['person null', () => sign({ ...good(), p: null })],
        ['person missing', () => { const o = good(); delete o.p; return sign(o); }],
        ['broken base64 (signed garbage)', () => rawTicket('@@@@')],
        ['valid base64 of text that is not JSON', () => rawTicket(b64url('not json'))],
        ['JSON null', () => rawTicket(b64url('null'))],
        ['JSON array', () => rawTicket(b64url('[1,2]'))],
        ['JSON string', () => rawTicket(b64url('"s"'))],
        ['empty first part', () => rawTicket('')],
        ['three parts a.b.c, unsigned', 'a.b.c'],
    ];
    for (const [name, mk] of cases) {
        it(`401 + Cache-Control: no-store for ${name}`, async () => {
            const before = (await status()).counts;
            const t = typeof mk === 'function' ? mk() : mk;
            const path = t === null ? '/stream' : streamPath(t);
            const s = await connect(path);
            assert.equal(s.status, 401);
            assert.equal(s.headers['cache-control'], 'no-store');
            assert.equal(s.headers['x-content-type-options'], 'nosniff');
            await s.waitFor(() => s.ended);
            assert.equal(s.raw.length, 0);
            const after = (await status()).counts;
            assert.equal(after.refusedTicket, before.refusedTicket + 1);
            assert.equal(after.opened, before.opened);
        });
    }

    it('a three-part ticket body.sig.extra is accepted (only the first two parts count)', async () => {
        const first = b64url(JSON.stringify(good()));
        const s = await open('x', 1, { ticket: `${rawTicket(first)}.extra.more` });
        assert.equal(s.status, 200);
    });
    it('a three-part ticket whose first two parts do not verify is refused', async () => {
        const first = b64url(JSON.stringify(good()));
        const sig = rawTicket(first).split('.')[1];
        const s = await open('x', 1, { ticket: `${first}.x${sig}.extra` });
        assert.equal(s.status, 401);
    });
    it('the ticket may be exactly 512 characters, not 513', async () => {
        const base = rawTicket(b64url(JSON.stringify(good())));
        const pad = (n) => `${base}.${'x'.repeat(n - base.length - 1)}`;
        const ok = await open('x', 1, { ticket: pad(512) });
        assert.equal(pad(512).length, 512);
        assert.equal(ok.status, 200);
        const bad = await open('x', 1, { ticket: pad(513) });
        assert.equal(bad.status, 401);
    });
    it('ignores extra fields in the ticket and accepts a fractional expiry', async () => {
        const s = await open('x', 1, { ticket: ticketFor({ ...good(), extra: 'x', e: nowS() + 300.5 }) });
        assert.equal(s.status, 200);
    });
    it('quirk: padded base64 (with =) in the first part is accepted when it is what was signed', async () => {
        const first = Buffer.from(JSON.stringify(good())).toString('base64'); // standard alphabet, padding kept
        const s = await open('x', 1, { ticket: rawTicket(first) });
        assert.equal(s.status, 200);
    });
});

// ================================================================ stream: line
describe('/stream line', () => {
    lifecycle();

    it('200 with the SSE headers and exactly "retry: 3000" as the first bytes', async () => {
        const s = await open(slug(), 1);
        assert.equal(s.status, 200);
        assert.equal(s.headers['content-type'], 'text/event-stream; charset=utf-8');
        assert.equal(s.headers['cache-control'], 'no-cache, no-store, no-transform');
        assert.equal(s.headers['x-accel-buffering'], 'no');
        assert.equal(s.headers.connection, 'keep-alive');
        assert.equal(s.headers['x-content-type-options'], 'nosniff');
        await s.waitFor((t) => t.length >= RETRY.length);
        await sleep(200);
        assert.equal(s.text(), RETRY, 'nothing else on a quiet line');
        assert.equal(s.ended, false);
    });

    it('frame is "id: <id>\\nevent: <type>\\ndata: <JSON>\\n\\n" byte for byte', async () => {
        const shop = slug();
        const s = await openOk(shop, 7);
        await pushRows(shop, [row(41, 7, 'order_paid', { a: 1 })]);
        await s.waitFrames(1);
        assert.equal(s.text(), `${RETRY}id: 41\nevent: order_paid\ndata: {"a":1}\n\n`);
    });

    it('the event type loses everything outside [a-z_]', async () => {
        const shop = slug();
        const s = await openOk(shop, 7);
        const types = [['order.created', 'ordercreated'], ['Order_Paid2', 'rder_aid'], ['a-b c', 'abc'], ['x\ny', 'xy'], ['é日', ''], ['_', '_'], [5, ''], [null, ''], ['', '']];
        let id = 0;
        for (const [type] of types) { await pushRows(shop, [{ id: ++id, person: 7, type, payload: {} }]); }
        await s.waitFrames(types.length);
        const got = s.frames();
        types.forEach(([, want], i) => { assert.equal(got[i].raw, `id: ${i + 1}\nevent: ${want}\ndata: {}\n\n`, JSON.stringify(types[i][0])); });
    });
    it('a row without a type has an empty event name', async () => {
        const shop = slug();
        const s = await openOk(shop, 7);
        await pushRaw(JSON.stringify({ shops: { [shop]: [{ id: 1, person: 7 }] } }));
        await s.waitFrames(1);
        assert.equal(s.frames()[0].raw, 'id: 1\nevent: \ndata: {}\n\n');
    });

    it('only the ticket person gets an event; other people in the shop never see it', async () => {
        const shop = slug();
        const a = await openOk(shop, 7);
        const b = await openOk(shop, 8);
        await pushRows(shop, [row(1, 8, 'for_b'), row(2, 7, 'for_a'), row(3, 99, 'for_nobody')]);
        await a.waitFrames(1); await b.waitFrames(1);
        await sleep(300);
        assert.deepEqual(a.frames().map((f) => f.raw), ['id: 2\nevent: for_a\ndata: {}\n\n']);
        assert.deepEqual(b.frames().map((f) => f.raw), ['id: 1\nevent: for_b\ndata: {}\n\n']);
    });
    it('the same person id in another shop gets nothing', async () => {
        const one = slug(); const two = slug();
        const a = await openOk(one, 7);
        const b = await openOk(two, 7);
        await pushRows(one, [row(1, 7)]);
        await a.waitFrames(1);
        await sleep(300);
        assert.equal(b.frames().length, 0);
    });
    it('every line of the same person gets the event', async () => {
        const shop = slug();
        const lines = [await openOk(shop, 7), await openOk(shop, 7), await openOk(shop, 7)];
        await pushRows(shop, [row(1, 7, 'x')]);
        for (const l of lines) { await l.waitFrames(1); assert.equal(l.frames()[0].raw, 'id: 1\nevent: x\ndata: {}\n\n'); }
    });
    it('events arrive in order, one frame each', async () => {
        const shop = slug();
        const s = await openOk(shop, 7);
        await pushRows(shop, [row(1, 7), row(2, 7), row(3, 7)]);
        await pushRows(shop, [row(4, 7)]);
        await s.waitFrames(4);
        assert.deepEqual(s.frames().map((f) => f.id), ['1', '2', '3', '4']);
    });
    it('the line closes with the client: /health drops the count', async () => {
        const before = (await health()).clients;
        const s = await openOk(slug(), 7);
        assert.equal((await health()).clients, before + 1);
        await s.close();
        for (let i = 0; i < 60 && (await health()).clients !== before; i++) { await sleep(50); }
        assert.equal((await health()).clients, before);
    });
    it('/status counts a line as opened, with its shop figures', async () => {
        const before = (await status()).counts;
        const shop = slug();
        await openOk(shop, 7);
        await openOk(shop, 7);
        await openOk(shop, 8);
        const st = await status();
        assert.equal(st.counts.opened, before.opened + 3);
        assert.deepEqual(st.shops[shop], { lines: 3, people: 2, buffered: 0, lastEvent: 0, lastAt: null });
        await pushRows(shop, [row(4, 7), row(9, 8)]);
        const after = (await status()).shops[shop];
        assert.equal(after.buffered, 2);
        assert.equal(after.lastEvent, 9);
        assert.ok(isIso(after.lastAt));
    });
});

// ================================================================ stream: resume
describe('/stream resume', () => {
    lifecycle();

    /** ids 1..10, odd ones for person 7, even ones for person 8 */
    async function seeded() {
        const shop = slug();
        await pushRows(shop, Array.from({ length: 10 }, (_, i) => row(i + 1, i % 2 === 0 ? 7 : 8, 'e')));
        return shop;
    }
    const ids = (s) => s.frames().map((f) => f.id);

    it('no after: nothing replayed, only events newer than the shop last id', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 7);
        await sleep(200);
        assert.equal(s.text(), RETRY);
        await pushRows(shop, [row(11, 7)]);
        await s.waitFrames(1);
        assert.deepEqual(ids(s), ['11']);
    });
    it('after <= 0, after=0, after=-3, after=abc all mean "from now"', async () => {
        const shop = await seeded();
        for (const after of ['0', '-3', 'abc', '', 'NaN']) {
            const s = await openOk(shop, 7, { after });
            await sleep(150);
            assert.equal(s.text(), RETRY, `after=${after}`);
        }
    });
    it('after=<id>: the buffered events after it for this person are replayed first, oldest first, then live', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 7, { after: 3 });
        await s.waitFrames(3); // 5, 7, 9
        assert.deepEqual(ids(s), ['5', '7', '9']);
        await pushRows(shop, [row(11, 7)]);
        await s.waitFrames(4);
        assert.deepEqual(ids(s), ['5', '7', '9', '11']);
    });
    it('Last-Event-ID alone works the same as after', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 8, { lastEventId: 4 });
        await s.waitFrames(3); // 6, 8, 10
        assert.deepEqual(ids(s), ['6', '8', '10']);
    });
    it('the larger of Last-Event-ID and after wins, either way round', async () => {
        const shop = await seeded();
        const a = await openOk(shop, 7, { lastEventId: 3, after: 7 });
        await a.waitFrames(1); await sleep(150);
        assert.deepEqual(ids(a), ['9']);
        const b = await openOk(shop, 7, { lastEventId: 7, after: 3 });
        await b.waitFrames(1); await sleep(150);
        assert.deepEqual(ids(b), ['9']);
    });
    it('a junk Last-Event-ID counts as 0, so after still decides', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 7, { lastEventId: 'abc', after: 5 });
        await s.waitFrames(2);
        assert.deepEqual(ids(s), ['7', '9']);
    });
    it('after at the last id replays nothing and later events still come', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 7, { after: 10 });
        await sleep(150);
        assert.equal(s.text(), RETRY);
        await pushRows(shop, [row(11, 7)]);
        await s.waitFrames(1);
        assert.deepEqual(ids(s), ['11']);
    });
    it('after above the shop last id: events up to that id are skipped for this line (id <= after never goes out)', async () => {
        const shop = slug();
        await pushRows(shop, [row(1, 7), row(2, 7), row(3, 7)]);
        const s = await openOk(shop, 7, { after: 50 });
        await pushRows(shop, [row(20, 7)]);
        await sleep(300);
        assert.equal(s.frames().length, 0);
        await pushRows(shop, [row(60, 7)]);
        await s.waitFrames(1);
        assert.deepEqual(ids(s), ['60']);
    });
    it('a fresh shop: no after, the first push comes through', async () => {
        const shop = slug();
        const s = await openOk(shop, 7);
        await pushRows(shop, [row(1, 7)]);
        await s.waitFrames(1);
        assert.deepEqual(ids(s), ['1']);
    });
    it('replay holds back other people events', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 8, { after: 1 });
        await s.waitFrames(5); // 2,4,6,8,10
        assert.deepEqual(ids(s), ['2', '4', '6', '8', '10']);
    });
    it('quirk: after is read with Number(): 0x5 is 5', async () => {
        const shop = await seeded();
        const s = await openOk(shop, 7, { after: '0x5' });
        await s.waitFrames(2);
        assert.deepEqual(ids(s), ['7', '9']);
    });

    it('the shop keeps its last 2000 events: after 2100 pushed, a resume from 1 starts at 101', async () => {
        const shop = slug();
        const rows = Array.from({ length: 2100 }, (_, i) => row(i + 1, 7, 'e'));
        const r = await pushRows(shop, rows);
        assert.equal(r.text, '{"ok":true,"taken":2100}');
        assert.equal((await status()).shops[shop].buffered, KEEP_EVENTS);
        const s = await openOk(shop, 7, { after: 1 });
        await s.waitFrames(KEEP_EVENTS, 15000);
        const got = ids(s);
        assert.equal(got.length, KEEP_EVENTS);
        assert.equal(got[0], '101');
        assert.equal(got[got.length - 1], '2100');
    });
});

// ================================================================ stream: caps
describe('/stream caps', () => {
    lifecycle();

    it('the 9th line of one person in one shop is 429 + Retry-After: 15; others are unaffected', async () => {
        const shop = slug();
        for (let i = 0; i < MAX_PER_PERSON; i++) { await openOk(shop, 7); }
        const before = (await status()).counts;
        for (let i = 0; i < 2; i++) {
            const s = await open(shop, 7);
            assert.equal(s.status, 429);
            assert.equal(s.headers['retry-after'], '15');
            assert.equal(s.headers['x-content-type-options'], 'nosniff');
            await s.waitFor(() => s.ended);
            assert.equal(s.raw.length, 0);
        }
        const after = (await status()).counts;
        assert.equal(after.refusedPerson, before.refusedPerson + 2);
        assert.equal(after.refusedFull, before.refusedFull);
        assert.equal(after.opened, before.opened);
        // another person in the same shop, and the same person in another shop, still get in
        await openOk(shop, 8);
        await openOk(slug(), 7);
    });
    it('closing a line frees the place for that person', async () => {
        const shop = slug();
        const lines = [];
        for (let i = 0; i < MAX_PER_PERSON; i++) { lines.push(await openOk(shop, 7)); }
        assert.equal((await open(shop, 7)).status, 429);
        await lines[0].close();
        let ok = false;
        for (let i = 0; i < 60 && !ok; i++) {
            const s = await open(shop, 7);
            ok = s.status === 200;
            if (!ok) { await sleep(50); }
        }
        assert.ok(ok, 'a new line after one closed');
    });

    it('a full address (or full hub) is 503 + Retry-After: 15; checks run origin, ticket, capacity, then person', async () => {
        const startClients = (await health()).clients;
        const cap = Math.min(MAX_PER_IP, MAX_CLIENTS - startClients);
        assert.ok(cap >= MAX_PER_PERSON + 1, `need room for ${MAX_PER_PERSON + 1} lines (cap ${cap}); start the hub with bigger caps`);
        const heavy = slug();
        for (let i = 0; i < MAX_PER_PERSON; i++) { await openOk(heavy, 7); }
        for (let i = MAX_PER_PERSON; i < cap; i++) { await openOk(slug(), 100 + i); }
        const before = (await status()).counts;

        // capacity
        const full = await open(slug(), 555);
        assert.equal(full.status, 503);
        assert.equal(full.headers['retry-after'], '15');
        assert.equal(full.headers['x-content-type-options'], 'nosniff');
        await full.waitFor(() => full.ended);
        assert.equal(full.raw.length, 0);

        // capacity comes before the per-person cap: person 7 already holds 8 lines, still 503, not 429
        const heavyAgain = await open(heavy, 7);
        assert.equal(heavyAgain.status, 503);

        // ticket comes before capacity
        const badTicket = await open('x', 1, { ticket: 'garbage' });
        assert.equal(badTicket.status, 401);
        const expired = await open('x', 1, { ticket: ticketFor({ s: 'x', p: 1, e: nowS() - 5 }) });
        assert.equal(expired.status, 401);

        // origin comes before ticket
        const badOrigin = await open('x', 1, { origin: BAD_ORIGIN, ticket: 'garbage' });
        assert.equal(badOrigin.status, 403);
        const badOriginGood = await open(slug(), 556, { origin: BAD_ORIGIN });
        assert.equal(badOriginGood.status, 403);

        const after = (await status()).counts;
        assert.equal(after.refusedFull, before.refusedFull + 2);
        assert.equal(after.refusedTicket, before.refusedTicket + 2);
        assert.equal(after.refusedPerson, before.refusedPerson);
        assert.equal(after.opened, before.opened);

        // a place frees up, a new line gets in
        await OPEN.find((s) => s.status === 200).close();
        let ok = false;
        for (let i = 0; i < 60 && !ok; i++) {
            const s = await open(slug(), 557);
            ok = s.status === 200;
            if (!ok) { await sleep(50); }
        }
        assert.ok(ok, 'a new line after one closed');
    });
});

// ================================================================ payload bytes
describe('event payload bytes (JSON.stringify of the parsed payload)', () => {
    lifecycle();

    /** [name, payload field as raw JSON text (undefined = leave it out), expected data line] */
    const R = String.raw;
    const BS = String.fromCharCode(92);
    const U = (hex) => `${BS}u${hex}`; // a JSON unicode escape, built so no tool rewrites it
    const C = (...codes) => String.fromCharCode(...codes);
    const CASES = [
        ['escaped non-ASCII is decoded', `["${U('00e9')}${U('65e5')}${U('d83d')}${U('de00')}${U('00E9')}"]`, `["${C(0xe9, 0x65e5, 0xd83d, 0xde00, 0xe9)}"]`],
        ['U+2028 and U+2029 stay raw (escaped in, raw out)', `["${U('2028')}${U('2029')}"]`, `["${C(0x2028, 0x2029)}"]`],
        ['U+2028 raw in, raw out', `["a${C(0x2028)}b"]`, `["a${C(0x2028)}b"]`],
        // key order and structure
        ['key order kept', R`{"z":1,"a":2}`, R`{"z":1,"a":2}`],
        ['integer-like keys sort first (JS object order)', R`{"b":1,"2":2,"1":3}`, R`{"1":3,"2":2,"b":1}`],
        ['duplicate key: last value, first position', R`{"a":1,"b":2,"a":3}`, R`{"a":3,"b":2}`],
        ['nested arrays and objects', R`{"a":[1,[2,{"b":[]}],{}],"c":{"d":{"e":null}},"f":[{"g":[[],[{}]]}]}`, R`{"a":[1,[2,{"b":[]}],{}],"c":{"d":{"e":null}},"f":[{"g":[[],[{}]]}]}`],
        ['whitespace removed', ' { "a" : [ 1 , 2 ] ,\n "b" : { } } ', R`{"a":[1,2],"b":{}}`],
        ['__proto__ is an ordinary key', R`{"__proto__":{"x":1},"y":2}`, R`{"__proto__":{"x":1},"y":2}`],
        ['empty containers', R`[{},[],{"a":{}}]`, R`[{},[],{"a":{}}]`],
        // text
        ['non-ASCII stays raw', '{"k":"é日本語😀 ✓"}', '{"k":"é日本語😀 ✓"}'],
        ['"/" is not escaped, "\\/" is decoded', R`["a/b\/c"]`, R`["a/b/c"]`],
        ['quote and backslash are escaped', R`["q\"b\\z"]`, R`["q\"b\\z"]`],
        ['control characters are escaped (lower-case hex)', R`["a\u0001b\n\t\r\b\f\u001F\u0000"]`, R`["a\u0001b\n\t\r\b\f\u001f\u0000"]`],
        ['DEL (U+007F) stays raw', R`["\u007f"]`, '['+'"\x7f"'+']'],
        ['a lone surrogate is written as an escape', R`["\ud800x\udc00"]`, R`["\ud800x\udc00"]`],
        // numbers
        ['1.0 is 1', '1.0', '1'],
        ['1.5e300 is 1.5e+300', '1.5e300', '1.5e+300'],
        ['-0 is 0', '-0', '0'],
        ['-0.0 is 0', '-0.0', '0'],
        ['0.1', '0.1', '0.1'],
        ['0.30000000000000004 keeps its digits', '0.30000000000000004', '0.30000000000000004'],
        ['1e20 is written out, 1e21 is exponent form', '[1e20,1e21]', '[100000000000000000000,1e+21]'],
        ['1e-6 is plain, 1e-7 is exponent form', '[0.000001,1e-7,1E-7]', '[0.000001,1e-7,1e-7]'],
        ['5e-324 (smallest double)', '5e-324', '5e-324'],
        ['an integer above 2^53 loses its tail', '9007199254740993', '9007199254740992'],
        ['a 30-digit integer becomes exponent form', '123456789012345678901234567890', '1.2345678901234568e+29'],
        ['2E2 and 1.10', '[2E2,1.10,-1.50]', '[200,1.1,-1.5]'],
        ['1e400 overflows to null', '1e400', 'null'],
        ['negative exponent integer', '-5', '-5'],
        // scalars and missing
        ['number payload', '42', '42'],
        ['zero payload', '0', '0'],
        ['true payload', 'true', 'true'],
        ['false payload (not replaced by {})', 'false', 'false'],
        ['null payload is {}', 'null', '{}'],
        ['missing payload is {}', undefined, '{}'],
        ['array payload', R`[null,true,"a",1.0]`, R`[null,true,"a",1]`],
        ['plain string payload that is not JSON', R`"not json"`, '{}'],
        ['broken JSON in a string', R`"{broken"`, '{}'],
        ['empty string', R`""`, '{}'],
        ['blank string', R`"   "`, '{}'],
        // a string holding JSON is parsed
        ['string holding an object', R`"{\"z\":1,\"a\":[1.0,2]}"`, R`{"z":1,"a":[1,2]}`],
        ['string holding a padded object', R`"  {\"a\" : 1}\n"`, R`{"a":1}`],
        ['string holding a number', R`"5"`, '5'],
        ['string holding null', R`"null"`, 'null'],
        ['string holding true', R`"true"`, 'true'],
        ['string holding a JSON string', R`"\"x\""`, '"x"'],
        ['string holding -0', R`"-0"`, '0'],
        ['string holding 1e400', R`"1e400"`, 'null'],
        ['string holding integer-like keys', R`"{\"b\":1,\"1\":2}"`, R`{"1":2,"b":1}`],
    ];

    for (const [name, field, want] of CASES) {
        it(name, async () => {
            const shop = slug();
            const s = await openOk(shop, 7);
            const body = `{"shops":{"${shop}":[{"id":1,"person":7,"type":"t"${field === undefined ? '' : `,"payload":${field}`}}]}}`;
            const r = await pushRaw(Buffer.from(body, 'utf8'));
            assert.equal(r.text, '{"ok":true,"taken":1}');
            await s.waitFrames(1);
            assert.equal(s.text(), `${RETRY}id: 1\nevent: t\ndata: ${want}\n\n`);
        });
    }

    it('a replayed frame has the same bytes as the live one', async () => {
        const shop = slug();
        const live = await openOk(shop, 7);
        const body = `{"shops":{"${shop}":[{"id":1,"person":7,"type":"t","payload":{"z":1.0,"2":"é/","a":[-0,1e21]}}]}}`;
        await pushRaw(Buffer.from(body, 'utf8'));
        await live.waitFrames(1);
        const replay = await openOk(shop, 7, { after: 0.5 }); // 0.5 > 0: replay everything after it
        await replay.waitFrames(1);
        assert.equal(replay.frames()[0].raw, live.frames()[0].raw);
        assert.equal(live.frames()[0].raw, 'id: 1\nevent: t\ndata: {"2":"é/","z":1,"a":[0,1e+21]}\n\n');
    });
});

// ================================================================ status
describe('/status', () => {
    lifecycle();

    it('unsigned, wrongly signed or stale is 401 (no body, nosniff)', async () => {
        const bad = [
            {},
            { 'x-live-time': String(nowS()) },
            signed('status', { secret: 'z'.repeat(40) }),
            signed(''),
            signed('{}'),
            signed('status', { time: nowS() - 130 }),
            signed('status', { time: nowS() + 130 }),
            (() => { const h = signed('status'); h['x-live-signature'] = h['x-live-signature'].toUpperCase(); return h; })(),
        ];
        for (const h of bad) {
            const r = await statusReq(h);
            assert.equal(r.status, 401, JSON.stringify(h));
            assert.equal(r.body.length, 0);
            assertCommon(r);
        }
    });
    it('a push signature does not open /status (it covers the body "status" only)', async () => {
        const r = await statusReq(signed('{"shops":{}}'));
        assert.equal(r.status, 401);
    });
    it('a bad /status signature does not count as a bad push', async () => {
        const before = (await status()).counts;
        await statusReq({});
        assert.equal((await status()).counts.badPushes, before.badPushes);
    });

    it('200 + no-store + JSON with the documented keys and types', async () => {
        const shop = slug();
        await openOk(shop, 7);
        await pushRows(shop, [row(1, 7)]);
        const r = await statusReq();
        assert.equal(r.status, 200);
        assertCommon(r);
        assert.equal(r.headers['cache-control'], 'no-store');
        assert.equal(r.headers['content-type'], 'application/json');
        const j = JSON.parse(r.text);
        assert.deepEqual(Object.keys(j).sort(), ['at', 'caps', 'counts', 'cpuPct', 'lines', 'loop', 'machine', 'memory', 'node', 'ok', 'service', 'shops', 'source', 'started', 'up']);
        assert.equal(j.ok, true);
        assert.equal(j.source, 'push');
        assert.ok(isIso(j.at), 'at');
        assert.ok(isIso(j.started), 'started');
        assert.ok(Number.isInteger(j.up) && j.up >= 0, 'up');
        assert.equal(typeof j.node, 'string');
        assert.ok(Number.isInteger(j.lines) && j.lines >= 1, 'lines');

        assert.deepEqual(Object.keys(j.caps).sort(), ['keepEvents', 'keepMinutes', 'lines', 'perAddress', 'perPerson']);
        assert.deepEqual(j.caps, { lines: MAX_CLIENTS, perPerson: MAX_PER_PERSON, perAddress: MAX_PER_IP, keepEvents: KEEP_EVENTS, keepMinutes: 15 });

        assert.equal(typeof j.shops, 'object');
        for (const [k, v] of Object.entries(j.shops)) {
            assert.match(k, /^[a-z0-9_-]{1,64}$/);
            assert.deepEqual(Object.keys(v).sort(), ['buffered', 'lastAt', 'lastEvent', 'lines', 'people']);
            for (const f of ['lines', 'people', 'buffered', 'lastEvent']) { assert.ok(Number.isInteger(v[f]) && v[f] >= 0, `${k}.${f}`); }
            assert.ok(v.lastAt === null || isIso(v.lastAt), `${k}.lastAt`);
        }
        assert.deepEqual(j.shops[shop], { lines: 1, people: 1, buffered: 1, lastEvent: 1, lastAt: j.shops[shop].lastAt });
        assert.ok(isIso(j.shops[shop].lastAt));

        assert.deepEqual(Object.keys(j.counts).sort(), ['badPushes', 'lastPushAt', 'opened', 'pushes', 'refusedFull', 'refusedPerson', 'refusedTicket', 'taken']);
        for (const f of ['opened', 'refusedFull', 'refusedPerson', 'refusedTicket', 'pushes', 'badPushes', 'taken']) { assert.ok(Number.isInteger(j.counts[f]) && j.counts[f] >= 0, `counts.${f}`); }
        assert.ok(isIso(j.counts.lastPushAt));

        assert.deepEqual(Object.keys(j.memory).sort(), ['heapTotal', 'heapUsed', 'rss']);
        for (const f of ['rss', 'heapUsed', 'heapTotal']) { assert.ok(isNum(j.memory[f]) && j.memory[f] > 0, `memory.${f}`); }

        assert.ok(numOrNull(j.cpuPct), 'cpuPct');
        assert.ok(j.loop === null || (typeof j.loop === 'object' && ['p50', 'p99', 'max'].every((f) => numOrNull(j.loop[f]))), 'loop');
        if (j.loop) { assert.deepEqual(Object.keys(j.loop).sort(), ['max', 'p50', 'p99']); }
        assert.ok(j.service === null || (typeof j.service === 'object' && !Array.isArray(j.service)), 'service');

        assert.deepEqual(Object.keys(j.machine).sort(), ['cpus', 'free', 'load', 'memory']);
        assert.ok(Array.isArray(j.machine.load) && j.machine.load.length === 3 && j.machine.load.every(isNum), 'machine.load');
        assert.ok(Number.isInteger(j.machine.cpus) && j.machine.cpus >= 1);
        assert.ok(isNum(j.machine.memory) && j.machine.memory > 0);
        assert.ok(isNum(j.machine.free) && j.machine.free >= 0);
    });

    it('counts move by delta: refusedTicket on a bad ticket, badPushes on a bad push, pushes and taken on good ones', async () => {
        const a = (await status()).counts;
        await connect('/stream?t=bad');
        await pushRaw('{"shops":{}}', {});
        const shop = slug();
        await pushRows(shop, [row(1, 1), row(2, 1)]);
        const b = (await status()).counts;
        assert.equal(b.refusedTicket - a.refusedTicket, 1);
        assert.equal(b.badPushes - a.badPushes, 1);
        assert.equal(b.pushes - a.pushes, 1);
        assert.equal(b.taken - a.taken, 2);
    });

    it('lines and the per-shop figures follow open and closed lines', async () => {
        const shop = slug();
        const a = await openOk(shop, 1);
        await openOk(shop, 2);
        let st = await status();
        assert.equal(st.shops[shop].lines, 2);
        assert.equal(st.shops[shop].people, 2);
        await a.close();
        for (let i = 0; i < 60; i++) {
            st = await status();
            if (st.shops[shop].lines === 1) { break; }
            await sleep(50);
        }
        assert.equal(st.shops[shop].lines, 1);
        assert.equal(st.shops[shop].people, 1);
    });
});

// ================================================================ heartbeat (slow)
describe('heartbeat', () => {
    lifecycle();
    it('a quiet line gets ": hb\\n\\n" after about 15 to 20 seconds', { skip: !SLOW && 'set HUB_SLOW=1', timeout: 45000 }, async () => {
        const s = await openOk(slug(), 7);
        const t0 = Date.now();
        await s.waitFor((t) => t.length > RETRY.length, 30000);
        const waited = Date.now() - t0;
        assert.equal(s.text(), `${RETRY}: hb\n\n`);
        assert.ok(waited >= 14000 && waited <= 22000, `first heartbeat after ${waited} ms`);
    });
});
