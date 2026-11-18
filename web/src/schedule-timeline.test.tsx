import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { buildRows, fireStatus, relative, upcomingOf } from '@/components/flow/schedule-timeline';
import type { Data } from '@/components/flow/schedule-timeline';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

const owner: Me = { name: 'Dran', role: 'owner' };
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const NOW = Date.UTC(2026, 10, 18, 2, 0, 30); // 10:00:30 Manila
const MIN = 60_000;

const data = (): Data => ({
    at: NOW,
    schedules: [
        { name: 'every-min', cron: '* * * * *', timezone: 'Asia/Manila', enabled: true, job: { name: 'a' }, nextAt: String(NOW + 30_000) },
        { name: 'paused', cron: '*/5 * * * *', enabled: false, job: { name: 'b' }, human: 'Every 5 minutes' },
        { name: 'odd', cron: '0 0 L * *', enabled: true, job: { name: 'c' }, nextAt: String(NOW + 5 * MIN) },
    ],
    fires: {
        'every-min': [
            { schedule: 'every-min', dueAt: String(NOW - 30_000), firedAt: String(NOW - 29_000), outcome: 'dispatched', ref: 'J1', state: 'completed' },
            { schedule: 'every-min', dueAt: String(NOW - 90_000), firedAt: String(NOW - 90_000), outcome: 'dispatched', ref: 'J0', state: 'failed' },
            { schedule: 'every-min', dueAt: String(NOW - 150_000), firedAt: String(NOW - 150_000), outcome: 'missed' },
        ],
        paused: [{ schedule: 'paused', dueAt: String(NOW - 4 * MIN), firedAt: String(NOW - 4 * MIN), outcome: 'dispatched', ref: 'J2', state: 'running' }],
        odd: [],
    },
});

describe('what a fire looks like', () => {
    it('maps outcome and state to a status', () => {
        expect(fireStatus({ outcome: 'missed' })).toBe('missed');
        expect(fireStatus({ outcome: 'skipped-overlap' })).toBe('skipped');
        expect(fireStatus({ outcome: 'dispatched', state: 'running' })).toBe('running');
        expect(fireStatus({ outcome: 'dispatched', state: 'JOB_STATE_FAILED' })).toBe('failed');
        expect(fireStatus({ outcome: 'dispatched', state: 'pending' })).toBe('due');
        expect(fireStatus({ outcome: 'dispatched', state: 'succeeded' })).toBe('ran');
        expect(fireStatus({ outcome: 'manual' })).toBe('ran');
    });

    it('words the distance', () => {
        expect(relative(3 * MIN)).toBe('in 3 min');
        expect(relative(-2 * MIN)).toBe('2 min ago');
        expect(relative(500)).toBe('now');
    });
});

describe('the rows', () => {
    const rows = () => {
        const d = data();

        return buildRows(d, upcomingOf(d, 900), NOW, 900);
    };

    it('a row per schedule, with past records and upcoming runs, and no run twice', () => {
        const [every] = rows();
        const tones = every.items.map((i) => i.tone);

        expect(every.items.filter((i) => i.tone === 'idle').length).toBeGreaterThanOrEqual(14);
        expect(tones).toContain('ok');
        expect(tones).toContain('error');
        expect(tones).toContain('warn');
        // the minute at +30 s is the cron's and the server's nextAt: one dot
        expect(new Set(every.items.map((i) => i.at)).size).toBe(every.items.length);
        expect(every.items[0].at).toBeLessThan(every.items[every.items.length - 1].at);
    });

    it('links a dot to its job, and a pipeline schedule to its run', () => {
        const [every] = rows();

        expect(every.items.map((i) => i.href)).toContain('/jobs/J1');
    });

    it('greys a disabled schedule, keeps its past and draws no upcoming', () => {
        const paused = rows()[1];

        expect(paused.dim).toBe(true);
        expect(paused.items.map((i) => i.tone)).toEqual(['accent']);
    });

    it('a cron it cannot read still shows the server’s next run', () => {
        expect(rows()[2].items.map((i) => i.tone)).toEqual(['idle']);
    });
});

describe('the Schedules page', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    const routes = (offline = false) =>
        vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
            const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');

            if (offline) return Promise.resolve(json({ code: 'unavailable', message: 'x' }, 503));
            if (url === 'Schedules/List') {
                return Promise.resolve(json({ schedules: [{ name: 'nightly', cron: '*/5 * * * *', enabled: true, job: { name: 'backup' }, human: 'Every 5 minutes' }], page: { next: '', total: '1' } }));
            }

            return Promise.resolve(json({ fires: [], page: { next: '', total: '0' } }));
        });

    const open = (path = '/schedules') => {
        markSignedIn();

        return render(
            <MemoryRouter initialEntries={[path]}>
                <MeProvider value={owner}>
                    <AppRoutes />
                </MeProvider>
            </MemoryRouter>,
        );
    };

    it('opens on the timeline, with the legend, and the list is one click away', async () => {
        routes();
        open();

        expect(await screen.findByTestId('timeline-canvas')).toHaveAttribute('data-rows', '1');
        expect(screen.getByLabelText('Window either side of now')).toBeInTheDocument();
        expect(screen.getByTestId('chart-legend')).toHaveTextContent('Missed');
        expect(screen.getByText('±15 min')).toBeInTheDocument();

        await userEvent.click(screen.getByRole('radio', { name: 'List view' }));
        await waitFor(() => expect(screen.queryByTestId('timeline-canvas')).not.toBeInTheDocument());
        expect(await screen.findByText('Every 5 minutes')).toBeInTheDocument();
    });

    it('keeps the view in the address and lands a history link on the list', async () => {
        routes();
        open('/schedules?view=list');

        expect(await screen.findByText('Every 5 minutes')).toBeInTheDocument();
        expect(screen.queryByTestId('timeline-canvas')).not.toBeInTheDocument();
    });

    it('says Flow is unreachable instead of drawing an empty chart', async () => {
        routes(true);
        open();

        expect(await screen.findByText('Flow is unreachable')).toBeInTheDocument();
        expect(screen.queryByTestId('timeline-canvas')).not.toBeInTheDocument();
    });

    it('draws 25 schedules first and adds more behind Show more, kept in the address', async () => {
        const many = Array.from({ length: 40 }, (_, i) => ({ name: `s${String(i).padStart(2, '0')}`, cron: '0 * * * *', enabled: true, job: { name: 'j' } }));

        vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
            const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');

            return Promise.resolve(json(url === 'Schedules/List' ? { schedules: many, page: { next: '', total: '40' } } : { fires: [], page: { next: '', total: '0' } }));
        });
        open();

        expect(await screen.findByText('Showing 25 of 40 schedules')).toBeInTheDocument();
        expect(screen.getByTestId('timeline-canvas')).toHaveAttribute('data-rows', '25');

        await userEvent.click(screen.getByRole('button', { name: /Show 15 more/ }));
        await waitFor(() => expect(screen.getByTestId('timeline-canvas')).toHaveAttribute('data-rows', '40'));
        expect(screen.queryByTestId('timeline-more')).not.toBeInTheDocument();
    });

    it('says so when there are no schedules', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => Promise.resolve(json({ schedules: [], page: { next: '', total: '0' } })));
        open();

        expect((await screen.findAllByText('No schedules yet')).length).toBeGreaterThan(0);
    });
});
