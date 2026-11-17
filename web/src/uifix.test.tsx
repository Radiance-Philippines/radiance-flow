import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { FlowNav } from '@/components/flow/flow-nav';
import { setupOf } from '@/components/flow/github-types';
import { kindOf, plainMessage } from '@/lib/alerts';
import { eventName, fireOutcome } from '@/lib/words';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

const owner: Me = { name: 'Dran', role: 'owner' };
const staff: Me = { name: 'Sam', role: 'staff' };
const JOB = '01KB0000000000000000000JOB';
const REASON = 'Only the owner can do this.';

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

function flow(routes: Record<string, unknown>) {
    return vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
        const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');

        return Promise.resolve(url in routes ? json(routes[url]) : json({ code: 'unavailable', message: 'x' }, 503));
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

const alert = (n: number, extra: Record<string, unknown> = {}) => ({
    id: `A${n}`,
    kind: 'job.failed',
    subject: `job-${n}`,
    message: `job-${n} failed for good (job ${JOB}): boom`,
    at: String(Date.now() - 120_000),
    open: true,
    ...extra,
});

const overview = (alerts: unknown[], queues: unknown[] = []) => ({
    'Monitor/Overview': { status: 'running', queues, alertsOpen: alerts.length },
    'Monitor/Metrics': { points: [] },
    'Monitor/Alerts': { alerts, page: { next: '', total: String(alerts.length) } },
});

describe('friendly words', () => {
    it('gives every alert kind its plain label', () => {
        expect(kindOf('job.failed').label).toBe('Job failed');
        expect(kindOf('schedule.missed').label).toBe('Schedule missed');
        expect(kindOf('queue.wait').label).toBe('Queue wait');
    });

    it('writes an epoch number as a time and leaves the job id out', () => {
        const ms = Date.UTC(2026, 10, 17, 2, 0);
        const text = plainMessage(`schedule nightly missed its run at ${ms} (Flow was down)`);

        expect(text).not.toContain(String(ms));
        expect(text).toMatch(/missed its run at \w{3}, \w{3} \d+, \d+:\d{2} (AM|PM)|missed its run at \w{3} \w{3} \d+/);
        expect(plainMessage('late at 1763424000')).not.toContain('1763424000');
        expect(plainMessage(`x failed for good (job ${JOB}): boom`)).toBe('x failed for good: boom');
        // a time Flow wrote itself: plain local time, the zone only when it is not Manila
        const manila = plainMessage('schedule n missed its run at 2026-11-16 02:00 (Asia/Manila) (Flow was down)');

        expect(manila).toBe('schedule n missed its run at Mon, Nov 16, 2:00 AM (Flow was down)');
        expect(plainMessage('missed at 2026-11-16 02:00 (UTC) (Flow was down)')).toBe('missed at Mon, Nov 16, 10:00 AM (UTC) (Flow was down)');
    });

    it('names events and schedule outcomes in plain words', () => {
        expect(eventName('pull_request')).toBe('Pull request');
        expect(eventName('push')).toBe('Push');
        expect(eventName('some_new_event')).toBe('Some new event');
        expect(fireOutcome('dispatched')).toBe('ran');
        expect(fireOutcome('missed')).toBe('missed');
    });

    it('does not say "Last event" twice about a repository', () => {
        const s = setupOf({ fullName: 'a/b', flowFiles: 1, lastEvent: 'push', lastEventAt: '5' });

        expect(s.detail).not.toMatch(/Last event/);
    });
});

describe('the Overview alerts', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('shows staff a disabled Close with the reason, the owner a working one', async () => {
        flow(overview([alert(1)]));
        const { unmount } = open('/', staff);

        const close = await waitFor(() => {
            const b = document.querySelector('[data-test="alert-row"] [data-test="alert-close"]');

            expect(b).not.toBeNull();

            return b as HTMLButtonElement;
        });

        expect(close).toBeDisabled();
        expect(close).toHaveAttribute('title', REASON);
        unmount();
        open('/', owner);
        await waitFor(() => expect(document.querySelector('[data-test="alert-row"] [data-test="alert-close"]')).toBeEnabled());
    });

    it('tells staff in words, not just a hover title, that only the owner closes alerts', async () => {
        flow(overview([alert(1)]));
        open('/', staff);

        expect(await screen.findByText('Only the owner can close alerts.')).toBeInTheDocument();
    });

    it('uses the friendly kind and a readable message, never the raw kind or job id', async () => {
        flow(overview([alert(1), alert(2, { kind: 'schedule.missed', subject: 'nightly', message: 'schedule nightly missed its run at 1763424000000 (Flow was down)' })]));
        open('/', owner);

        expect(await screen.findByText('Job failed')).toBeInTheDocument();
        expect(screen.getByText('Schedule missed')).toBeInTheDocument();
        expect(screen.queryByText('job.failed')).not.toBeInTheDocument();
        expect(document.body.textContent).not.toContain('1763424000000');
        expect(document.body.textContent).not.toContain(JOB);
    });

    it('shows "Show all N" only above five alerts and then lists them all in a dialog, ten to a page', async () => {
        flow(overview([alert(1), alert(2)]));
        const { unmount } = open('/', owner);

        await screen.findAllByText(/failed for good/);
        expect(document.querySelector('[data-test="alerts-all"]')).toBeNull();
        unmount();

        flow(overview([1, 2, 3, 4, 5, 6, 7].map((n) => alert(n))));
        open('/', owner);

        const all = await waitFor(() => {
            const b = document.querySelector('[data-test="alerts-all"]');

            expect(b).not.toBeNull();

            return b as HTMLElement;
        });

        expect(all).toHaveTextContent('Show all 7');
        expect(document.querySelectorAll('[data-test="alert-row"]')).toHaveLength(5);
        await userEvent.click(all);

        const dialog = await screen.findByRole('dialog');

        expect(within(dialog).getByText('All open alerts')).toBeInTheDocument();
        expect(within(dialog).getByText(/Showing 1.7 of 7 alerts/)).toBeInTheDocument();
        expect(document.querySelectorAll('[data-test="alert-row"]')).toHaveLength(5);
    });

    it('has no search box on the queues table and marks the queue an alert links to', async () => {
        const queues = [
            { name: 'default', pending: 1 },
            { name: 'ribs', pending: 4 },
        ];
        flow(overview([], queues));
        open('/?queue=ribs#queues', owner);

        const row = await screen.findByText('ribs');

        expect(screen.queryByTestId('datatable-search')).not.toBeInTheDocument();
        expect(screen.getByText('default')).toBeInTheDocument();
        expect(row.closest('tr')?.className).toContain('ring-amber-500');
        expect(screen.getByText('default').closest('tr')?.className).not.toContain('ring-amber-500');
    });

    it('shows the alert detail with the friendly kind and a disabled Close for staff', async () => {
        flow({ ...overview([alert(1)]), 'Monitor/Alerts': { alerts: [alert(1)], page: { next: '', total: '1' } } });
        open('/alerts/A1', staff);

        const detail = await waitFor(() => {
            const d = document.querySelector('[data-test="alert-detail"]');

            expect(d).not.toBeNull();

            return d as HTMLElement;
        });

        expect(detail).toHaveTextContent('Job failed');
        expect(detail).not.toHaveTextContent('job.failed');
        expect(detail.querySelector('[data-test="alert-close"]')).toBeDisabled();
    });
});

describe('Repositories and repository detail', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    const app = {
        configured: true,
        appId: '1',
        name: 'Radiance Flow',
        org: 'Acme',
        installUrl: 'https://github.com/apps/x/installations/new',
        personalToken: true,
    };

    it('gives "Install on more repositories" to the owner and a disabled one with the reason to staff', async () => {
        flow({ 'Github/GetApp': app, 'Github/ListRepos': { repos: [], page: { next: '', total: '0' } } });
        const { unmount } = open('/repositories', owner);

        expect(await screen.findByRole('link', { name: /install on more repositories/i })).toHaveAttribute('href', app.installUrl);
        unmount();
        open('/repositories', staff);

        const b = await screen.findByRole('button', { name: /install on more repositories/i });

        expect(b).toBeDisabled();
        expect(b).toHaveAttribute('title', REASON);
        expect(screen.queryByRole('link', { name: /install on more repositories/i })).not.toBeInTheDocument();
    });

    it('lists a repository’s runs ten at a time and gives "Open run" an icon', async () => {
        const runs = Array.from({ length: 12 }, (_, i) => ({
            id: `R${i}`,
            pipeline: 'ci',
            number: String(i + 1),
            state: 'RUN_STATE_SUCCEEDED',
            sha: 'abcdef1234567',
            createdAt: String(Date.now() - 1000 * (i + 1)),
        }));
        const pulls = [{ number: '7', title: 'Add kits', author: 'dev', url: 'https://x/7', checkState: 'passed', runs: [{ id: 'R0', pipeline: 'ci' }] }];

        flow({
            'Github/GetApp': app,
            'Github/GetRepo': {
                repo: { fullName: 'Acme/app', defaultBranch: 'main', flowFiles: 1, pipelines: 1, lastEvent: 'push', lastEventAt: String(Date.now() - 60_000) },
                pipelines: [{ name: 'ci', path: '.flow/ci.yml', sha: 'abcdef1234567', updatedAt: String(Date.now()) }],
                runs,
                pulls,
            },
        });
        open('/repositories/Acme/app', owner);

        await screen.findByText('ci #1');
        expect(screen.queryByText('ci #12')).not.toBeInTheDocument();
        expect(screen.getByText(/Showing 1.10 of 12 runs/)).toBeInTheDocument();

        for (const link of document.querySelectorAll('[data-test="open-run"]')) {
            expect(link.querySelector('svg')).not.toBeNull();
        }

        // "Last event" is said once, and a raw setting name is never shown
        expect(document.body.textContent?.match(/Last event/g)).toHaveLength(1);
    });

    it('reads "using Flow’s personal GitHub token" instead of the setting name', async () => {
        flow({ 'Github/GetApp': app, 'Github/ListRepos': { repos: [], page: { next: '', total: '0' } } });
        open('/repositories', owner);

        expect(await screen.findByText(/Flow is also using its personal GitHub token/)).toBeInTheDocument();
        expect(document.body.textContent).not.toContain('github_token_file');
    });
});

describe('the secrets page words', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('says it in a plain sentence first and keeps the syntax in a small hint', async () => {
        flow({
            'Pipelines/List': { pipelines: [], page: { next: '' } },
            'Secrets/ListSecrets': { secrets: [], page: { next: '', total: '0' }, storeReady: true },
            'Secrets/ListVariables': { variables: [], page: { next: '', total: '0' } },
        });
        open('/secrets', owner);

        const hint = await screen.findByText('Using these in a pipeline');
        const details = hint.closest('details');

        // collapsed until opened
        expect(details).not.toHaveAttribute('open');
        expect(details).toHaveTextContent('${{ secrets.NAME }}');
        expect(screen.getByText(/The passwords, tokens and settings your pipelines can use/)).toBeInTheDocument();
    });
});

describe('the Flow nav', () => {
    afterEach(() => vi.restoreAllMocks());

    it('scrolls the active tab into view and fades the edge that has more tabs', async () => {
        const widths = vi.spyOn(HTMLElement.prototype, 'scrollWidth', 'get').mockReturnValue(1200);
        const client = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(300);
        const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
            // the strip spans 0..300; the active tab sits at 900..1000
            const active = this.getAttribute('aria-current') === 'page';

            return (active ? { left: 900, width: 100, right: 1000 } : { left: 0, width: 300, right: 300 }) as DOMRect;
        });

        render(
            <MemoryRouter initialEntries={['/alerts']}>
                <FlowNav />
            </MemoryRouter>,
        );

        const nav = screen.getByRole('navigation', { name: 'Flow' });

        // the least that shows the tab: its right edge (1000) clears the strip's right edge (300) less the fade
        await waitFor(() => expect(nav.scrollLeft).toBe(728));
        // scrolled away from the start with more behind it: both edges fade once the scroll is reported
        nav.dispatchEvent(new Event('scroll'));
        await waitFor(() => expect(nav).toHaveAttribute('data-more-left', 'true'));
        expect(screen.getByRole('link', { name: /alerts/i })).toHaveAttribute('aria-current', 'page');
        widths.mockRestore();
        client.mockRestore();
        rect.mockRestore();
    });

    it('gives every tab an icon', () => {
        render(
            <MemoryRouter initialEntries={['/']}>
                <FlowNav />
            </MemoryRouter>,
        );

        for (const a of screen.getByRole('navigation', { name: 'Flow' }).querySelectorAll('a')) {
            expect(a.querySelector('svg')).not.toBeNull();
        }
    });
});
