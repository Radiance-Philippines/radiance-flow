import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import { ClientFrameSchema, ServerFrameSchema } from '@/gen/radiance/flow/v1/live_pb';
import { createHub, type Socket } from '@/lib/live';

function fakeSocket() {
    const sent: Uint8Array[] = [];
    const s = {
        readyState: 1,
        binaryType: 'blob',
        send: (b: Uint8Array) => sent.push(b),
        close: vi.fn(() => s.onclose?.({} as CloseEvent)),
        onopen: null,
        onmessage: null,
        onclose: null,
        onerror: null,
    } as unknown as Socket & { sent: Uint8Array[] };

    (s as unknown as { sent: Uint8Array[] }).sent = sent;

    return s;
}

const frame = (f: Parameters<typeof create<typeof ServerFrameSchema>>[1]) =>
    ({ data: toBinary(ServerFrameSchema, create(ServerFrameSchema, f)).slice().buffer }) as MessageEvent;

describe('live hub', () => {
    it('subscribes with an empty ticket (the cookie is the grant) and tells the page about events', () => {
        const socket = fakeSocket();
        const hub = createHub(() => socket);
        const seen = vi.fn();

        hub.watch(['flow.jobs'], seen);
        socket.onopen?.({} as Event);

        const first = fromBinary(ClientFrameSchema, (socket as unknown as { sent: Uint8Array[] }).sent[0]);

        expect(first.frame.case).toBe('subscribe');
        expect(first.frame.value).toMatchObject({ id: 'flow.jobs', topic: 'flow.jobs', ticket: '' });

        socket.onmessage?.(frame({ frame: { case: 'hello', value: { subscribed: 'flow.jobs' } } }));
        expect(hub.state()).toBe('ws');

        socket.onmessage?.(frame({ frame: { case: 'event', value: { sub: 'flow.jobs' } } }));
        socket.onmessage?.(frame({ frame: { case: 'event', value: { sub: 'flow.runners' } } }));
        expect(seen).toHaveBeenCalledTimes(1);
        expect(seen).toHaveBeenCalledWith('flow.jobs', undefined);
    });

    it('is down when the socket drops, and lets go when nothing is watched', () => {
        vi.useFakeTimers();
        const socket = fakeSocket();
        const hub = createHub(() => socket);
        const stop = hub.watch(['flow.alerts'], () => undefined);

        socket.onopen?.({} as Event);
        socket.onmessage?.(frame({ frame: { case: 'hello', value: { subscribed: 'flow.alerts' } } }));
        expect(hub.state()).toBe('ws');

        stop();
        expect(socket.close).toHaveBeenCalled();
        expect(hub.state()).toBe('down');
        hub.close();
        vi.useRealTimers();
    });
});
