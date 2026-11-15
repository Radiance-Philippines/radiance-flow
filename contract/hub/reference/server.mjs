// Reference copy of the POS v3 live hub (push mode is the contract).
// Source: Radiance-Philippines/radiance-pos live-hub/server.mjs at origin/main 9044ba4d2469560f4ffd6f0d4228aa58c696fb7b.
// Copied unchanged below this header; do not edit. Flow compat routes must behave like this file.
// radiance-pos live hub (owner, 2026-10-24: "does event loop helps here????", "a dedicated cron that switches each
// shop to process", then "Move the hub to our VPS" with "as long as the store platform doesn't get disturbed so can we
// add a cap here"). One always-on Node.js process (an event loop) holds every screen's live line for every shop, so
// the lines cost the shops' website (posv3) no PHP worker. Where the events come from (LIVE_SOURCE):
//
// - push (the VPS): tools/live-forward.php, a cron loop on the shops' host, goes shop by shop once a second and POSTs
//   the new rows of rpos_events (core/Events.php) to /push, signed; the hub keeps the last few minutes of each shop
//   so a screen that reconnects gets what it missed;
// - sqlite (a hub on the shops' own host, and the tests): the hub reads each watched shop's pos.sqlite itself,
//   read-only, once a second.
//
//   GET  /stream?t=<ticket>&after=<event id>   the live line; the ticket comes from posv3 (modules/live: live/ticket)
//   POST /push                                 new events (push), X-Live-Time + X-Live-Signature: HMAC-SHA256
//   GET  /health                               {ok, source, clients, shops, up}
//   GET  /status                               the worker's state for admin.radianceph.com (tools/live-forward.php
//                                              fetches it and writes run/live-status.json), signed like a push over
//                                              the body "status": open lines per shop, pushes, memory, CPU, the event
//                                              loop's delay, and the machine's load (Radiance Store shares it)
//
// A ticket is <base64url JSON {s: shop, p: person, e: expiry (unix s)}>.<base64url HMAC-SHA256 of the first part>,
// signed with the secret posv3 shares (LIVE_SECRET, or "secret" in LIVE_CONFIG). A screen gets its own person's
// events of its own shop, nothing else.
//
// Caps, so the hub can never crowd out what else runs on the machine (Radiance Store on the VPS): at most MAX_CLIENTS
// lines, MAX_PER_PERSON per person, MAX_PER_IP per address, a pushed body of at most 2 MB, a bounded buffer per shop;
// the systemd unit (live-hub/live-hub.service) also caps its CPU and memory and runs it at the lowest priority.
// No dependencies: node:http(s), node:crypto, node:sqlite (Node 22.13+ / 24).
import http from 'node:http';
import https from 'node:https';
import { createHmac, timingSafeEqual } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { cpus, freemem, homedir, loadavg, totalmem } from 'node:os';
import { monitorEventLoopDelay } from 'node:perf_hooks';

const env = process.env;
const fileConfig = (() => {
    const path = env.LIVE_CONFIG || join(homedir(), 'radiance-pos', 'run', 'live-hub.json');
    try { return JSON.parse(readFileSync(path, 'utf8')); } catch { return {}; }
})();
const secretFromFile = (() => {
    if (!env.LIVE_SECRET_FILE) { return ''; }
    try { return readFileSync(env.LIVE_SECRET_FILE, 'utf8').trim(); } catch { return ''; }
})();
const SECRET = env.LIVE_SECRET || secretFromFile || fileConfig.secret || '';
const SOURCE = env.LIVE_SOURCE === 'push' ? 'push' : 'sqlite';
const TENANTS = env.TENANTS_DIR || fileConfig.tenants || join(homedir(), 'radiance-pos', 'tenants');
const ORIGINS = (env.ALLOWED_ORIGINS || fileConfig.origins || 'https://posv3.radianceph.com').split(',').map((o) => o.trim()).filter(Boolean);
const PORT = Number(env.PORT || 3000);
const HOST = env.HOST || '0.0.0.0';
const TICK_MS = 1000;
const HEARTBEAT_MS = 15000;
const IDLE_CLOSE_MS = 60000;
const MAX_CLIENTS = Number(env.LIVE_MAX_CLIENTS || 1500);
const MAX_PER_PERSON = 8;
const MAX_PER_IP = Number(env.LIVE_MAX_PER_IP || 60);
const BATCH = 500;
const KEEP_EVENTS = 2000;
const KEEP_MS = 15 * 60 * 1000;
const MAX_PUSH_BYTES = 2 * 1024 * 1024;
const PUSH_SKEW_S = 120;

if (SECRET.length < 32) {
    console.error('live-hub: no secret (LIVE_SECRET, LIVE_SECRET_FILE or live-hub.json "secret", 32+ characters)');
    process.exit(1);
}

/** shop slug -> {clients: Set, idleSince, (sqlite) db, after, latest, (push) events: [], maxId} */
const shops = new Map();
let clientCount = 0;
const perIp = new Map();
const started = Date.now();
// what /status tells: lines opened and refused (by why), pushes taken and refused
const stats = { opened: 0, refusedFull: 0, refusedPerson: 0, refusedTicket: 0, pushes: 0, badPushes: 0, taken: 0, lastPushAt: 0 };
// the event loop's own delay and the process's CPU, measured over the last minute
// (the histogram counts the 20 ms sampling interval itself: only the time past it is the loop's delay)
const LOOP_RES_MS = 20;
const loopDelay = monitorEventLoopDelay({ resolution: LOOP_RES_MS });
loopDelay.enable();
const loopMs = (ns) => Math.max(0, Math.round((ns / 1e6 - LOOP_RES_MS) * 100) / 100);
let minute = { at: Date.now(), cpu: process.cpuUsage(), loop: null, cpuPct: null };
let DatabaseSync = null;
if (SOURCE === 'sqlite') {
    ({ DatabaseSync } = await import('node:sqlite'));
}

const b64url = (buf) => Buffer.from(buf).toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

/** The ticket's {shop, person} when its signature and expiry hold, else null */
export function verifyTicket(ticket, secret = SECRET, now = Date.now() / 1000) {
    if (typeof ticket !== 'string' || ticket.length > 512 || !ticket.includes('.')) { return null; }
    const [body, sig] = ticket.split('.', 2);
    const want = b64url(createHmac('sha256', secret).update(body).digest());
    const a = Buffer.from(sig || '');
    const b = Buffer.from(want);
    if (a.length !== b.length || !timingSafeEqual(a, b)) { return null; }
    let data;
    try { data = JSON.parse(Buffer.from(body.replace(/-/g, '+').replace(/_/g, '/'), 'base64').toString('utf8')); } catch { return null; }
    if (!data || typeof data.s !== 'string' || !/^[a-z0-9_-]{1,64}$/.test(data.s) || !Number.isInteger(data.p) || data.p <= 0 || !Number.isFinite(data.e) || data.e < now) { return null; }
    return { shop: data.s, person: data.p };
}

/** A push's signature: hex HMAC-SHA256 of "<time>.<body>", and the time within PUSH_SKEW_S of ours */
export function verifyPush(time, signature, body, secret = SECRET, now = Date.now() / 1000) {
    const t = Number(time);
    if (!Number.isFinite(t) || Math.abs(now - t) > PUSH_SKEW_S || typeof signature !== 'string') { return false; }
    const want = createHmac('sha256', secret).update(`${time}.`).update(body).digest('hex');
    const a = Buffer.from(signature);
    const b = Buffer.from(want);
    return a.length === b.length && timingSafeEqual(a, b);
}

function shopFor(slug) {
    let shop = shops.get(slug);
    if (shop) { return shop; }
    if (SOURCE === 'sqlite') {
        const file = join(TENANTS, slug, 'pos.sqlite');
        if (!existsSync(file)) { return null; }
        const db = new DatabaseSync(file, { readOnly: true });
        shop = {
            db,
            // the rows after an id for the people watching (a JSON list), oldest first
            after: db.prepare('SELECT event_id, person_id, type, payload FROM rpos_events WHERE event_id > ? AND person_id IN (SELECT value FROM json_each(?)) ORDER BY event_id LIMIT ' + BATCH),
            latest: db.prepare('SELECT COALESCE(MAX(event_id), 0) AS id FROM rpos_events WHERE person_id = ?'),
            clients: new Set(),
            idleSince: 0,
        };
    } else {
        if (!/^[a-z0-9_-]{1,64}$/.test(slug)) { return null; }
        shop = { events: [], maxId: 0, clients: new Set(), idleSince: 0 };
    }
    shops.set(slug, shop);
    return shop;
}

function closeShop(slug, shop) {
    if (shop.db) {
        try { shop.db.close(); } catch { /* already closed */ }
    }
    shops.delete(slug);
}

function frame(row) {
    const type = String(row.type).replace(/[^a-z_]/g, '');
    let data = '{}';
    try { data = JSON.stringify(typeof row.payload === 'string' ? JSON.parse(row.payload) : row.payload); } catch { /* a broken row goes as {} */ }
    return `id: ${row.event_id}\nevent: ${type}\ndata: ${data}\n\n`;
}

function send(shop, row, now) {
    for (const c of shop.clients) {
        if (c.person === row.person_id && row.event_id > c.last) {
            c.res.write(frame(row));
            c.last = row.event_id;
            c.wrote = now;
        }
    }
}

/** push: the events a forwarder sent, kept for a while (a screen that reconnects gets what it missed) and sent on */
export function accept(pushed, now = Date.now()) {
    let taken = 0;
    for (const [slug, rows] of Object.entries(pushed || {})) {
        if (!Array.isArray(rows)) { continue; }
        const shop = shopFor(slug);
        if (!shop) { continue; }
        for (const r of rows) {
            const row = { event_id: Number(r.id), person_id: Number(r.person), type: String(r.type || ''), payload: r.payload ?? {}, at: now };
            if (!Number.isInteger(row.event_id) || row.event_id <= shop.maxId || !Number.isInteger(row.person_id)) { continue; }
            shop.events.push(row);
            shop.maxId = row.event_id;
            shop.lastAt = now;
            send(shop, row, now);
            taken++;
        }
        while (shop.events.length > KEEP_EVENTS || (shop.events.length && now - shop.events[0].at > KEEP_MS)) { shop.events.shift(); }
    }
    return taken;
}

// sqlite: shop by shop, once a second, what is new for the people watching; both: idle shops are let go
setInterval(() => {
    const now = Date.now();
    for (const [slug, shop] of shops) {
        if (shop.clients.size === 0) {
            if (!shop.idleSince) { shop.idleSince = now; }
            // a push shop keeps its recent events while screens may come back
            if (now - shop.idleSince > (SOURCE === 'push' ? KEEP_MS : IDLE_CLOSE_MS)) { closeShop(slug, shop); }
            continue;
        }
        shop.idleSince = 0;
        if (SOURCE !== 'sqlite') { continue; }
        let from = Infinity;
        const people = new Set();
        for (const c of shop.clients) { from = Math.min(from, c.last); people.add(c.person); }
        let rows;
        try {
            rows = shop.after.all(from, JSON.stringify([...people]));
        } catch (e) {
            console.error(`live-hub ${slug}: ${e.message}`);
            for (const c of shop.clients) { c.res.end(); }
            closeShop(slug, shop);
            continue;
        }
        for (const row of rows) { send(shop, row, now); }
    }
}, TICK_MS).unref();

// a comment line now and then, so no proxy sees an idle line
setInterval(() => {
    const now = Date.now();
    for (const shop of shops.values()) {
        for (const c of shop.clients) {
            if (now - c.wrote >= HEARTBEAT_MS) { c.res.write(': hb\n\n'); c.wrote = now; }
        }
    }
}, 5000).unref();

function cors(req, res) {
    const origin = req.headers.origin;
    if (origin && ORIGINS.includes(origin)) {
        res.setHeader('Access-Control-Allow-Origin', origin);
        res.setHeader('Vary', 'Origin');
        return true;
    }
    return !origin;
}

function stream(req, res, url) {
    if (!cors(req, res)) {
        res.writeHead(403).end();
        return;
    }
    const who = verifyTicket(url.searchParams.get('t'));
    if (!who) {
        // the screen asks posv3 for a new ticket (rpos-live.js)
        stats.refusedTicket++;
        res.writeHead(401, { 'Cache-Control': 'no-store' }).end();
        return;
    }
    const ip = req.socket.remoteAddress || '';
    if (clientCount >= MAX_CLIENTS || (perIp.get(ip) || 0) >= MAX_PER_IP) {
        stats.refusedFull++;
        res.writeHead(503, { 'Retry-After': '15' }).end();
        return;
    }
    let shop;
    try { shop = shopFor(who.shop); } catch (e) { console.error(`live-hub ${who.shop}: ${e.message}`); shop = null; }
    if (!shop) {
        res.writeHead(404).end();
        return;
    }
    let mine = 0;
    for (const c of shop.clients) { if (c.person === who.person) { mine++; } }
    if (mine >= MAX_PER_PERSON) {
        stats.refusedPerson++;
        res.writeHead(429, { 'Retry-After': '15' }).end();
        return;
    }
    let last = Math.max(Number(req.headers['last-event-id']) || 0, Number(url.searchParams.get('after')) || 0);
    if (last <= 0) {
        if (SOURCE === 'sqlite') {
            try { last = Number(shop.latest.get(who.person).id) || 0; } catch { last = 0; }
        } else {
            last = shop.maxId;
        }
    }
    res.writeHead(200, {
        'Content-Type': 'text/event-stream; charset=utf-8',
        'Cache-Control': 'no-cache, no-store, no-transform',
        'X-Accel-Buffering': 'no',
        Connection: 'keep-alive',
    });
    res.write('retry: 3000\n\n');
    const client = { res, person: who.person, last, wrote: Date.now() };
    shop.clients.add(client);
    clientCount++;
    stats.opened++;
    perIp.set(ip, (perIp.get(ip) || 0) + 1);
    // push: what the screen missed while it was away (still in the buffer)
    if (SOURCE === 'push') {
        for (const row of shop.events) {
            if (row.person_id === client.person && row.event_id > client.last) { res.write(frame(row)); client.last = row.event_id; }
        }
    }
    req.socket.setTimeout(0);
    req.socket.setKeepAlive(true, 30000);
    let done = false;
    const gone = () => {
        if (done) { return; }
        done = true;
        shop.clients.delete(client);
        clientCount--;
        const n = (perIp.get(ip) || 1) - 1;
        if (n <= 0) { perIp.delete(ip); } else { perIp.set(ip, n); }
    };
    req.on('close', gone);
    res.on('error', gone);
}

function push(req, res) {
    if (SOURCE !== 'push') {
        res.writeHead(404).end();
        return;
    }
    const chunks = [];
    let size = 0;
    req.on('data', (c) => {
        size += c.length;
        if (size > MAX_PUSH_BYTES) { res.writeHead(413).end(); req.destroy(); return; }
        chunks.push(c);
    });
    req.on('end', () => {
        if (res.writableEnded) { return; }
        const body = Buffer.concat(chunks);
        if (!verifyPush(req.headers['x-live-time'], req.headers['x-live-signature'], body)) {
            stats.badPushes++;
            res.writeHead(401).end();
            return;
        }
        let data;
        try { data = JSON.parse(body.toString('utf8')); } catch { res.writeHead(400).end(); return; }
        const taken = accept(data && data.shops);
        stats.pushes++;
        stats.taken += taken;
        stats.lastPushAt = Date.now();
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, taken }));
    });
}

// every minute: the CPU the process used (percent of one core) and the event loop's delay, then a fresh window
setInterval(() => {
    const now = Date.now();
    const used = process.cpuUsage(minute.cpu);
    minute = {
        at: now,
        cpu: process.cpuUsage(),
        cpuPct: Math.round(((used.user + used.system) / 1000 / Math.max(1, now - minute.at)) * 1000) / 10,
        loop: { p50: loopMs(loopDelay.percentile(50)), p99: loopMs(loopDelay.percentile(99)), max: loopMs(loopDelay.max) },
    };
    loopDelay.reset();
}, 60000).unref();

/** The service's own memory and CPU caps as systemd set them (cgroup v2), when this machine shows them */
function cgroup() {
    try {
        const path = readFileSync('/proc/self/cgroup', 'utf8').trim().split('\n').find((l) => l.startsWith('0::'));
        if (!path) { return null; }
        const dir = join('/sys/fs/cgroup', path.slice(3));
        const read = (f) => { try { return readFileSync(join(dir, f), 'utf8').trim(); } catch { return null; } };
        const num = (v) => (v === null || v === 'max' ? null : Number(v));
        const cpuStat = Object.fromEntries((read('cpu.stat') || '').split('\n').filter(Boolean).map((l) => l.split(' ')).map(([k, v]) => [k, Number(v)]));
        const [quota, period] = (read('cpu.max') || 'max 100000').split(' ');
        return {
            memory: num(read('memory.current')),
            memoryHigh: num(read('memory.high')),
            memoryMax: num(read('memory.max')),
            cpuQuotaPct: quota === 'max' ? null : Math.round((Number(quota) / Number(period)) * 100),
            throttledMs: Number.isFinite(cpuStat.throttled_usec) ? Math.round(cpuStat.throttled_usec / 1000) : null,
            tasks: num(read('pids.current')),
            tasksMax: num(read('pids.max')),
        };
    } catch {
        return null;
    }
}

/** /status: what admin.radianceph.com shows about the worker (no person, no event content) */
export function status(now = Date.now()) {
    const perShop = {};
    for (const [slug, shop] of shops) {
        const people = new Set();
        for (const c of shop.clients) { people.add(c.person); }
        perShop[slug] = { lines: shop.clients.size, people: people.size, buffered: shop.events ? shop.events.length : 0, lastEvent: shop.maxId || 0, lastAt: shop.lastAt ? new Date(shop.lastAt).toISOString() : null };
    }
    const mem = process.memoryUsage();
    return {
        ok: true,
        source: SOURCE,
        at: new Date(now).toISOString(),
        started: new Date(started).toISOString(),
        up: Math.round((now - started) / 1000),
        node: process.version,
        lines: clientCount,
        caps: { lines: MAX_CLIENTS, perPerson: MAX_PER_PERSON, perAddress: MAX_PER_IP, keepEvents: KEEP_EVENTS, keepMinutes: KEEP_MS / 60000 },
        shops: perShop,
        counts: { ...stats, lastPushAt: stats.lastPushAt ? new Date(stats.lastPushAt).toISOString() : null },
        memory: { rss: mem.rss, heapUsed: mem.heapUsed, heapTotal: mem.heapTotal },
        cpuPct: minute.cpuPct,
        loop: minute.loop || { p50: loopMs(loopDelay.percentile(50)), p99: loopMs(loopDelay.percentile(99)), max: loopMs(loopDelay.max) },
        service: cgroup(),
        machine: { load: loadavg().map((x) => Math.round(x * 100) / 100), cpus: cpus().length, memory: totalmem(), free: freemem() },
    };
}

const handler = (req, res) => {
    const url = new URL(req.url, 'http://hub');
    res.setHeader('X-Content-Type-Options', 'nosniff');
    if (url.pathname === '/health') {
        res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
        res.end(JSON.stringify({ ok: true, source: SOURCE, clients: clientCount, shops: shops.size, up: Math.round((Date.now() - started) / 1000) }));
        return;
    }
    if (url.pathname === '/status' && req.method === 'GET') {
        if (!verifyPush(req.headers['x-live-time'], req.headers['x-live-signature'], 'status')) {
            res.writeHead(401).end();
            return;
        }
        res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
        res.end(JSON.stringify(status()));
        return;
    }
    if (url.pathname === '/stream' && req.method === 'GET') { stream(req, res, url); return; }
    if (url.pathname === '/push' && req.method === 'POST') { push(req, res); return; }
    res.writeHead(404).end();
};

const server = env.TLS_CERT && env.TLS_KEY
    ? https.createServer({ cert: readFileSync(env.TLS_CERT), key: readFileSync(env.TLS_KEY) }, handler)
    : http.createServer(handler);
server.keepAliveTimeout = 0;
server.requestTimeout = 0;
server.headersTimeout = 15000;
server.maxConnections = MAX_CLIENTS + 100;
if (env.LIVE_NO_LISTEN !== '1') {
    server.listen(PORT, HOST, () => console.log(`live-hub (${SOURCE}) on ${HOST}:${PORT}${env.TLS_CERT ? ' (TLS)' : ''}, origins ${ORIGINS.join(' ')}`));
}
export { server };
