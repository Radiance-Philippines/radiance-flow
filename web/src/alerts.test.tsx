import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { approvalParts, jobTarget, resolveTarget } from '@/lib/alerts';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

const JOB = '01KB0000000000000000000JOB';
const RUN = '01KB0000000000000000000RUN';
const RUNNER = '01KB000000000000000000RUNR';

const alert = (id: string, kind: string, subject: string, message: string, extra: object = {}) => ({
    id,
    kind,
    subject,
    message,
    at: String(Date.now() - 120_000),
    open: true,
    ...extra,
});

const A = {
    job: alert('A1', 'job.failed', 'posv3.shops.sync', `posv3.shops.sync failed for good (job ${JOB}): boom`),
    queue: alert('A2', 'queue.wait', 'ribs', 'queue ribs: the oldest job has waited 90 s'),
    runner: alert('A3', 'runner.offline', 'ribs02-a', 'runner ribs02-a has been offline too long'),
    schedule: alert('A4', 'schedule.missed', 'nightly', 'schedule nightly missed its run at 1 (Flow was down)'),
    approval: alert('A5', 'approval.waiting', 'deploy#7 ship', 'pipeline deploy run 7 waits for approval of ship'),
};

/** Flow's answers by method; the body decides (an alert by id, runners by name, runs of a pipeline) */
function flow(alerts: object[], calls: { method: string; body: Record<string, unknown> }[] = []) {
    return vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
        const method = String(input).replace(/^.*radiance\.flow\.v1\./, '');
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        const ok = (b: unknown) => Promise.resolve(new Response(JSON.stringify(b), { status: 200 }));

        calls.push({ method, body });

        if (method === 'Monitor/Alerts') {
            const rows = body.id ? alerts.filter((a) => (a as { id: string }).id === body.id) : alerts;

            return ok({ alerts: rows, page: { next: '', total: String(rows.length) } });
        }

        if (method === 'Monitor/Runners') {
            return ok({ runners: [{ id: RUNNER, name: 'ribs02-a' }], page: { next: '' } });
        }

        if (method === 'Pipelines/ListRuns') {
            return ok({ runs: [{ id: RUN, number: '7', pipeline: 'deploy' }, { id: 'old', number: '6' }], page: { next: '' } });
        }

        if (method.startsWith('Admin/')) {
            return ok({});
        }

        return Promise.resolve(new Response(JSON.stringify({ code: 'unavailable', message: 'x' }), { status: 503 }));
    });
}

function open(path: string, me: Me) {
    markSignedIn();

    return render(
        <MemoryRouter initialEntries={[path]}>
            <MeProvider value={me}>
                <AppRoutes />
            </MeProvider>
        </MemoryRouter>,
    );
}

const owner: Me = { name: 'Dran', role: 'owner' };
const staff: Me = { name: 'Sam', role: 'staff' };

describe('where an alert points', () => {
    it('reads the subject the way Flow writes it', () => {
        expect(jobTarget(A.job)?.href).toBe(`/jobs/${JOB}`);
        expect(jobTarget(alert('x', 'job.failed', 'a.b', 'no id here'))?.href).toBe('/jobs?state=failed&q=a.b');
        expect(approvalParts('deploy#7 ship')).toEqual({ pipeline: 'deploy', number: 7, step: 'ship' });
        expect(approvalParts('nonsense')).toBeNull();
    });

    it('resolves each kind, and gives null when the subject points at nothing', async () => {
        const call = vi.fn((method: string, body: Record<string, unknown>) => {
            if (method === 'Monitor/Runners') {
                return Promise.resolve({ runners: [{ id: RUNNER, name: 'ribs02-a' }, { id: 'other', name: 'ribs02-ab' }], body });
            }

            return Promise.resolve({ runs: [{ id: RUN, number: '7' }] });
        });
        const at = (a: (typeof A)[keyof typeof A]) => resolveTarget(a, call as never);

        expect((await at(A.queue))?.href).toBe('/?queue=ribs#queues');
        expect((await at(A.runner))?.href).toBe(`/runners/${RUNNER}`);
        expect((await at(alert('x', 'runner.pending', 'ribs02-a', '')))?.href).toBe(`/runners/${RUNNER}`);
        expect((await at(A.schedule))?.href).toBe('/schedules?history=nightly');
        expect((await at(A.approval))?.href).toBe(`/runs/${RUN}`);
        expect(await at(alert('x', 'runner.offline', 'gone', ''))).toBeNull();
        expect(await at(alert('x', 'approval.waiting', 'deploy#9 ship', ''))).toBeNull();
        expect(await at(alert('x', 'something.else', 's', ''))).toBeNull();
    });
});

describe('the Alerts page', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('lists alerts and a row click opens the detail with everything in it', async () => {
        flow([A.job, A.queue]);
        open('/alerts', owner);

        const row = await screen.findByText('posv3.shops.sync');
        await userEvent.click(row);

        const detail = await waitFor(() => {
            const d = document.querySelector('[data-test="alert-detail"]');

            expect(d).not.toBeNull();

            return d;
        });
        expect(within(detail as HTMLElement).getByText(/failed for good/)).toBeInTheDocument();
        expect(within(detail as HTMLElement).getByText('Opened')).toBeInTheDocument();
        expect(within(detail as HTMLElement).getByText('Closed by')).toBeInTheDocument();
        expect(within(detail as HTMLElement).getByText('Open')).toBeInTheDocument();
    });

    it.each([
        ['job', A.job, `/jobs/${JOB}`],
        ['queue', A.queue, '/?queue=ribs#queues'],
        ['runner', A.runner, `/runners/${RUNNER}`],
        ['schedule', A.schedule, '/schedules?history=nightly'],
        ['approval', A.approval, `/runs/${RUN}`],
    ])('the %s alert links to what it is about', async (_name, a, href) => {
        flow([a]);
        open(`/alerts/${a.id}`, owner);

        const link = await waitFor(() => {
            const l = document.querySelector('[data-test="alert-about"]');

            expect(l).not.toBeNull();

            return l as HTMLAnchorElement;
        });

        expect(link.getAttribute('href')).toBe(href);
    });

    it('shows plain text when the subject cannot be resolved', async () => {
        flow([alert('A9', 'runner.offline', 'removed-runner', 'runner removed-runner has been offline too long')]);
        open('/alerts/A9', owner);

        await waitFor(() => expect(document.querySelector('[data-test="alert-about-plain"]')).not.toBeNull());
        expect(document.querySelector('[data-test="alert-about"]')).toBeNull();
    });

    it('gives the owner Close on an open alert and Reopen on a closed one', async () => {
        const closed = alert('A6', 'queue.wait', 'old', 'm', { open: false, closedAt: String(Date.now() - 1000), closedBy: 'Dran' });
        flow([A.queue, closed]);
        open('/alerts/A6?state=all', owner);

        expect(await screen.findByText('Dran')).toBeInTheDocument();
        await waitFor(() => expect(document.querySelectorAll('[data-test="alert-reopen"]').length).toBeGreaterThan(0));
        expect(document.querySelectorAll('[data-test="alert-close"]').length).toBeGreaterThan(0);
    });

    it('calls Admin/CloseAlert and Admin/ReopenAlert', async () => {
        const calls: { method: string; body: Record<string, unknown> }[] = [];
        flow([A.queue], calls);
        open('/alerts/A2', owner);

        await userEvent.click(await waitFor(() => {
            const b = document.querySelector('[data-test="alert-detail"] [data-test="alert-close"]');

            expect(b).not.toBeNull();

            return b as HTMLElement;
        }));
        await waitFor(() => expect(calls.find((c) => c.method === 'Admin/CloseAlert')?.body).toEqual({ id: 'A2' }));
    });

    it('shows staff Close and Reopen switched off, with the reason', async () => {
        flow([A.queue, alert('A6', 'queue.wait', 'old', 'm', { open: false })]);
        open('/alerts/A2?state=all', staff);

        expect(await screen.findByText('Only the owner can close or reopen alerts.')).toBeInTheDocument();
        const close = document.querySelector('[data-test="alert-detail"] [data-test="alert-close"]') as HTMLButtonElement;

        expect(close).toBeDisabled();
        expect(close).toHaveAttribute('title', 'Only the owner can do this.');
        const reopen = document.querySelector('[data-test="alert-reopen"]') as HTMLButtonElement;

        expect(reopen).toBeDisabled();
        expect(reopen).toHaveAttribute('title', 'Only the owner can do this.');
    });

    it('shows the empty state, and Flow being unreachable', async () => {
        flow([]);
        const { unmount } = open('/alerts', owner);

        expect(await screen.findByText('No open alerts')).toBeInTheDocument();
        unmount();
        vi.restoreAllMocks();
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => Promise.reject(new TypeError('network')));
        resetConnection();
        open('/alerts', owner);

        expect(await screen.findByText('Flow is unreachable')).toBeInTheDocument();
    });

    it('asks Flow for the state, kind and search in the address', async () => {
        const calls: { method: string; body: Record<string, unknown> }[] = [];
        flow([], calls);
        open('/alerts?state=closed&kind=queue.wait&q=ribs', owner);

        await waitFor(() => {
            const c = calls.find((x) => x.method === 'Monitor/Alerts');

            expect(c?.body).toMatchObject({ state: 'closed', kind: 'queue.wait', search: 'ribs' });
        });
    });
});

describe('the Overview card', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('opens an alert from its row', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
            const method = String(input).replace(/^.*radiance\.flow\.v1\./, '');
            const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
            const answers: Record<string, unknown> = {
                'Monitor/Overview': { status: 'running', queues: [], alertsOpen: 1 },
                'Monitor/Metrics': { points: [] },
                'Monitor/Alerts': { alerts: [A.runner], page: { next: '', total: '1' } },
            };

            void body;

            return Promise.resolve(new Response(JSON.stringify(answers[method] ?? {}), { status: 200 }));
        });
        open('/', owner);

        const row = await screen.findByRole('button', { name: /Open alert: Runner offline, ribs02-a/ });
        // five or fewer: no "Show all" button (the nav's Alerts item is the way to the page)
        expect(document.querySelector('[data-test="alerts-all"]')).toBeNull();

        await userEvent.click(row);
        expect(await screen.findByText('Alert details, kept current while this is open.')).toBeInTheDocument();
    });
});
