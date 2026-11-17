/*
 * Flow's live lines for this app: one WebSocket to wss://<this host>/ws with binary protobuf frames (live.proto).
 * The session cookie grants the `flow.*` topics, so a Subscribe carries an empty ticket. A page asks for the topics
 * it watches (flow.jobs, flow.runners, flow.runs, flow.alerts, flow.logs:<job id>); an event only says "something
 * changed there", and the page reads its visible data again. While the socket is down the page polls instead.
 */
import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { ClientFrameSchema, ServerFrameSchema, type LiveEvent } from '@/gen/radiance/flow/v1/live_pb';

export type LiveState = 'ws' | 'down';

/** `event` carries the payload (JSON bytes): a log chunk's text rides on it */
export type Listener = (topic: string, event?: LiveEvent['event']) => void;

export type Socket = Pick<WebSocket, 'readyState' | 'send' | 'close' | 'binaryType'> & {
    onopen: ((ev: Event) => void) | null;
    onmessage: ((ev: MessageEvent) => void) | null;
    onclose: ((ev: CloseEvent) => void) | null;
    onerror: ((ev: Event) => void) | null;
};

export type LiveHub = {
    watch: (topics: string[], onEvent: Listener) => () => void;
    state: () => LiveState;
    onState: (cb: (s: LiveState) => void) => () => void;
    close: () => void;
};

const OPEN = 1;

export const wsUrl = (loc: Pick<Location, 'protocol' | 'host'> = window.location): string =>
    `${loc.protocol === 'https:' ? 'wss:' : 'ws:'}//${loc.host}/ws`;

/** `open` is injectable for tests */
export function createHub(open: () => Socket = () => new WebSocket(wsUrl()) as unknown as Socket): LiveHub {
    const wanted = new Map<string, Set<Listener>>();
    const stateListeners = new Set<(s: LiveState) => void>();
    let ws: Socket | null = null;
    let state: LiveState = 'down';
    let tries = 0;
    let retry: ReturnType<typeof setTimeout> | null = null;
    let ping: ReturnType<typeof setInterval> | null = null;
    let closed = false;

    const setState = (s: LiveState) => {
        if (s !== state) {
            state = s;
            stateListeners.forEach((cb) => cb(s));
        }
    };

    const send = (frame: Parameters<typeof create<typeof ClientFrameSchema>>[1]) => {
        if (ws?.readyState === OPEN) {
            ws.send(toBinary(ClientFrameSchema, create(ClientFrameSchema, frame)));
        }
    };

    const subscribe = (topic: string) =>
        send({ frame: { case: 'subscribe', value: { id: topic, ticket: '', topic, key: '', after: 0n } } });

    const connect = () => {
        if (closed || ws !== null || wanted.size === 0) {
            return;
        }

        const socket = open();

        socket.binaryType = 'arraybuffer';
        ws = socket;
        socket.onopen = () => {
            tries = 0;
            wanted.forEach((_l, topic) => subscribe(topic));
            ping = setInterval(
                () => send({ frame: { case: 'ping', value: { at: BigInt(Date.now()) } } }),
                25_000,
            );
        };
        socket.onmessage = (ev) => {
            if (!(ev.data instanceof ArrayBuffer)) {
                return;
            }

            try {
                const frame = fromBinary(ServerFrameSchema, new Uint8Array(ev.data));

                if (frame.frame.case === 'hello' && frame.frame.value.subscribed) {
                    setState('ws');
                } else if (frame.frame.case === 'event') {
                    const { sub: topic, event } = frame.frame.value;

                    wanted.get(topic)?.forEach((cb) => cb(topic, event));
                }
            } catch {
                /* a frame we can't read is skipped */
            }
        };
        socket.onclose = () => {
            if (ping) clearInterval(ping);
            ping = null;
            if (ws === socket) ws = null;
            setState('down');
            tries += 1;

            if (!closed && wanted.size > 0) {
                const wait = Math.min(30_000, 1000 * 2 ** Math.min(tries, 5)) * (0.75 + Math.random() * 0.5);

                retry = setTimeout(connect, wait);
            }
        };
        socket.onerror = () => socket.close();
    };

    return {
        watch(topics, onEvent) {
            for (const topic of topics) {
                let set = wanted.get(topic);

                if (!set) {
                    set = new Set();
                    wanted.set(topic, set);
                    subscribe(topic);
                }

                set.add(onEvent);
            }

            connect();

            return () => {
                for (const topic of topics) {
                    const set = wanted.get(topic);

                    set?.delete(onEvent);

                    if (set && set.size === 0) {
                        wanted.delete(topic);
                        send({ frame: { case: 'unsubscribe', value: { id: topic } } });
                    }
                }

                // nothing watched: let the line go until a page asks again
                if (wanted.size === 0 && ws) {
                    ws.close();
                }
            };
        },
        state: () => state,
        onState(cb) {
            stateListeners.add(cb);

            return () => {
                stateListeners.delete(cb);
            };
        },
        close() {
            closed = true;
            if (retry) clearTimeout(retry);
            ws?.close();
        },
    };
}

let hub: LiveHub | null = null;

export const liveHub = (): LiveHub => (hub ??= createHub());

/** How many views are asking for live data right now (the shell's "Live" badge shows only then) */
let watchers = 0;
const watcherListeners = new Set<() => void>();

export function registerWatcher(): () => void {
    watchers += 1;
    watcherListeners.forEach((cb) => cb());

    return () => {
        watchers -= 1;
        watcherListeners.forEach((cb) => cb());
    };
}

export const watcherCount = (): number => watchers;

export function onWatchers(cb: () => void): () => void {
    watcherListeners.add(cb);

    return () => {
        watcherListeners.delete(cb);
    };
}
