import { render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

const owner: Me = { name: 'Dran', role: 'owner' };
const JOB = '01KB0000000000000000000JOB';

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

function open(path: string) {
    markSignedIn();

    return render(
        <MemoryRouter initialEntries={[path]}>
            <MeProvider value={owner}>
                <AppRoutes />
            </MeProvider>
        </MemoryRouter>,
    );
}

describe('Schedules and error words', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('says what a schedule did in words, the zone once, and the job by name in the history', async () => {
        const routes: Record<string, unknown> = {
            'Schedules/List': {
                schedules: [
                    {
                        name: 'nightly',
                        job: { name: 'backup.db' },
                        human: 'At 02:00 every day (Asia/Manila)',
                        timezone: 'Asia/Manila',
                        enabled: true,
                        nextAt: String(Date.now() + 3_600_000),
                        lastAt: String(Date.now() - 3_600_000),
                        lastStatus: 'dispatched',
                    },
                ],
                page: { next: '', total: '1' },
            },
            'Schedules/History': {
                fires: [{ schedule: 'nightly', dueAt: String(Date.now() - 86_400_000), firedAt: String(Date.now() - 86_400_000), outcome: 'missed', ref: JOB, state: 'JOB_STATE_COMPLETED' }],
                page: { next: '', total: '1' },
            },
        };

        vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
            const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');

            return Promise.resolve(url in routes ? json(routes[url]) : json({ code: 'unavailable', message: 'x' }, 503));
        });
        open('/schedules?history=nightly');

        expect(await screen.findByText('(ran)')).toBeInTheDocument();
        expect(screen.getByText('At 02:00 every day (Asia/Manila)').textContent).not.toMatch(/Manila.*Manila/);

        const link = await screen.findByRole('link', { name: 'backup.db' });

        expect(link).toHaveAttribute('href', `/jobs/${JOB}`);
        expect(screen.getByText('missed')).toBeInTheDocument();
        expect(document.body.textContent).not.toContain('dispatched');
    });

    it('answers a refused read in plain words and keeps the server text under Technical details', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => Promise.resolve(json({ code: 'internal', message: 'the database is busy' }, 500)));
        open('/repositories');

        expect(await screen.findByText('Flow couldn’t load this')).toBeInTheDocument();
        expect(screen.queryByText('Flow said no')).not.toBeInTheDocument();

        const details = document.querySelector('[data-test="flow-error-details"]');

        expect(details).not.toHaveAttribute('open');
        expect(details).toHaveTextContent('the database is busy');
    });
});
