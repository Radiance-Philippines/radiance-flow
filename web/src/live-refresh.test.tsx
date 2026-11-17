import { act, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { JobLog, appendLog } from '@/components/flow/job-detail';
import type { JobDetail } from '@/components/flow/types';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession } from '@/lib/session';

type Fn = (topic: string, event?: { payload: Uint8Array }) => void;

// a fake live line: pages watch topics, the test pushes events
const hub = vi.hoisted(() => ({ listeners: new Map<string, Set<Fn>>() }));

vi.mock('@/lib/live', () => ({
    liveHub: () => ({
        state: () => 'ws',
        onState: () => () => undefined,
        close: () => undefined,
        watch: (topics: string[], cb: Fn) => {
            topics.forEach((t) => hub.listeners.set(t, (hub.listeners.get(t) ?? new Set()).add(cb)));

            return () => topics.forEach((t) => hub.listeners.get(t)?.delete(cb));
        },
    }),
    registerWatcher: () => () => undefined,
    onWatchers: () => () => undefined,
    watcherCount: () => 1,
}));

const push = (topic: string, body: object = {}) =>
    act(() => {
        hub.listeners.get(topic)?.forEach((cb) =>
            cb(topic, { payload: new TextEncoder().encode(JSON.stringify(body)) }),
        );
    });

const SETUP = '::group::Set up job\nRunner: ribs02-a\nWaited: 1.0 s\n::endgroup::\n';
const job = (tail: string) => ({
    job: { id: 'J1', spec: { name: 'ci.build', queue: 'ribs' }, state: 'JOB_STATE_RUNNING', attempts: 1 },
    attempts: [{ id: 'A1', number: 1, runner: 'ribs02-a', state: 'ATTEMPT_STATE_RUNNING', outputTail: btoa(tail) }],
});

describe('a running job streams its log', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
        hub.listeners.clear();
    });
    afterEach(() => vi.restoreAllMocks());

    it('appends live chunks after the fetched tail and a refetch does not show them twice', async () => {
        let answer = job(SETUP + 'one\n');
        const fetches = vi.spyOn(globalThis, 'fetch').mockImplementation(() =>
            Promise.resolve(new Response(JSON.stringify(answer), { status: 200 })),
        );

        const { container } = render(<JobLog id="J1" />);
        const shown = () => container.querySelector('pre')?.textContent ?? '';
        expect(await screen.findByText(/one/)).toBeInTheDocument();
        expect(screen.getByText('Set up job')).toBeInTheDocument();

        const before = fetches.mock.calls.length;

        await push('flow.logs:J1', { id: 'J1', text: 'two\n' });
        await push('flow.logs:J1', { id: 'J1', text: 'three\n' });
        expect(shown()).toBe('one\ntwo\nthree');
        expect(fetches.mock.calls.length).toBe(before); // no read per chunk

        // the job's state changed: it is read again, and the log is what Flow has (no duplicates)
        answer = job(SETUP + 'one\ntwo\nthree\nfour\n');
        await push('flow.jobs', { id: 'J1', state: 'running' });
        expect(await screen.findByText(/four/)).toBeInTheDocument();
        expect(shown()).toBe('one\ntwo\nthree\nfour');
    });

    it('keeps the Set up job section when it arrives live first', () => {
        const d = { job: { id: 'J1' }, attempts: [{ number: 1, outputText: '' }], payloadText: null, payloadJson: false } as unknown as JobDetail;
        const a = appendLog(d, SETUP);
        const b = appendLog(a, 'x'.repeat(70000));

        expect(a?.attempts?.[0].outputText).toBe(SETUP);
        expect(b?.attempts?.[0].outputText?.startsWith(SETUP)).toBe(true);
        expect(b?.attempts?.[0].outputText?.length).toBe(SETUP.length + 65536);
    });
});

describe('the Schedules page', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
        hub.listeners.clear();
    });
    afterEach(() => vi.restoreAllMocks());

    it('watches flow.schedules and flow.jobs and reads the list again on an event', async () => {
        const fetches = vi.spyOn(globalThis, 'fetch').mockImplementation(() =>
            Promise.resolve(new Response(JSON.stringify({ schedules: [], page: { next: '', total: '0' } }), { status: 200 })),
        );

        markSignedIn();
        render(
            <MemoryRouter initialEntries={['/schedules']}>
                <MeProvider value={{ name: 'Dran', role: 'owner' }}>
                    <AppRoutes />
                </MeProvider>
            </MemoryRouter>,
        );
        await waitFor(() => expect(hub.listeners.get('flow.schedules')?.size).toBe(1));
        expect(hub.listeners.get('flow.jobs')?.size).toBe(1);

        const lists = () => fetches.mock.calls.filter(([u]) => String(u).includes('Schedules/List')).length;
        const before = lists();

        await push('flow.schedules', { schedule: 'backup', outcome: 'dispatched' });
        await waitFor(() => expect(lists()).toBeGreaterThan(before));
    });
});

describe('the Alerts page', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
        hub.listeners.clear();
    });
    afterEach(() => vi.restoreAllMocks());

    it('watches flow.alerts and reads the list again when one opens or closes', async () => {
        const fetches = vi.spyOn(globalThis, 'fetch').mockImplementation(() =>
            Promise.resolve(new Response(JSON.stringify({ alerts: [], page: { next: '', total: '0' } }), { status: 200 })),
        );

        markSignedIn();
        render(
            <MemoryRouter initialEntries={['/alerts']}>
                <MeProvider value={{ name: 'Dran', role: 'owner' }}>
                    <AppRoutes />
                </MeProvider>
            </MemoryRouter>,
        );
        await waitFor(() => expect(hub.listeners.get('flow.alerts')?.size).toBe(1));

        const lists = () => fetches.mock.calls.filter(([u]) => String(u).includes('Monitor/Alerts')).length;
        const before = lists();

        await push('flow.alerts', { id: 'A1', by: 'Dran' });
        await waitFor(() => expect(lists()).toBeGreaterThan(before));
    });
});
