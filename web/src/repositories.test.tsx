import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

const json = (body: unknown, status = 200) => () => new Response(JSON.stringify(body), { status });

function flow(routes: Record<string, () => Response>) {
    return vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
        const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');
        const make = routes[url];

        return Promise.resolve(
            make ? make() : new Response(JSON.stringify({ code: 'unavailable', message: 'x' }), { status: 503 }),
        );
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

const limitsPanel = () =>
    waitFor(() => {
        const el = document.querySelector('[data-test="github-rate-limits"]');

        if (!el) {
            throw new Error('no rate limit row yet');
        }

        return el as HTMLElement;
    });

const owner: Me = { name: 'Dran', role: 'owner' };
const staff: Me = { name: 'Sam', role: 'staff' };

const none = { configured: false, org: 'Radiance-Philippines', connectUrl: '/github/app/connect' };
const connected = {
    configured: true,
    appId: '4242',
    slug: 'radiance-flow',
    name: 'Radiance Flow',
    org: 'Radiance-Philippines',
    installUrl: 'https://github.com/apps/radiance-flow/installations/new',
    settingsUrl: 'https://github.com/organizations/Radiance-Philippines/settings/apps/radiance-flow',
    installations: 1,
    repos: 2,
    webhookUrl: 'https://flow.radianceph.com/hooks/github-app',
    lastEvent: 'push',
    lastEventAt: String(Date.now() - 120_000),
    personalToken: true,
};
const repo = (fullName: string, extra: Record<string, unknown> = {}) => ({
    fullName,
    defaultBranch: 'main',
    pipelines: 1,
    flowFiles: 1,
    lastEvent: 'push',
    lastEventAt: String(Date.now() - 60_000),
    lastRunState: 'RUN_STATE_SUCCEEDED',
    lastRunAt: String(Date.now() - 50_000),
    ...extra,
});
const repos = (list: unknown[]) => json({ repos: list, page: { next: '', total: String(list.length) } });

describe('the Repositories page', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('offers Connect GitHub to the owner when no App exists', async () => {
        flow({ 'Github/GetApp': json(none), 'Github/ListRepos': repos([]) });
        open('/repositories', owner);

        const link = await screen.findByRole('link', { name: /connect github/i });

        expect(link).toHaveAttribute('href', '/github/app/connect');
        expect(screen.getByText(/Nothing is installed until you choose repositories/)).toBeInTheDocument();
    });

    it('turns Connect GitHub off for staff and says why', async () => {
        flow({ 'Github/GetApp': json(none), 'Github/ListRepos': repos([]) });
        open('/repositories', staff);

        expect(await screen.findByRole('button', { name: /connect github/i })).toBeDisabled();
        expect(screen.getAllByText(/Only the owner can/).length).toBeGreaterThan(0);
        expect(screen.queryByRole('link', { name: /connect github/i })).not.toBeInTheDocument();
    });

    it('shows the remaining GitHub rate limit of each credential and when Flow holds calls back', async () => {
        const soon = Math.floor(Date.now() / 1000) + 600;
        flow({
            'Github/GetApp': json({
                ...connected,
                rateLimits: [
                    { credential: 'app:77', limit: '5000', remaining: '4210', resetAt: String(soon), resource: 'core', updatedAt: String(Date.now()), blockedUntil: '0' },
                    { credential: 'personal', limit: '5000', remaining: '0', resetAt: String(soon), resource: 'core', updatedAt: String(Date.now()), blockedUntil: String(soon) },
                ],
            }),
            'Github/ListRepos': repos([]),
        });
        open('/repositories', owner);

        const panel = await limitsPanel();

        expect(panel).toHaveTextContent(/Installation 77: 4,210 of 5,000 left \(core\), resets/);
        expect(panel).toHaveTextContent(/Personal token: 0 of 5,000 left/);
        expect(panel).toHaveTextContent(/Flow is holding its calls back until/);
        expect(panel).not.toHaveTextContent(/ghs_|token":/);
    });

    it('says so when no call to GitHub has been made yet', async () => {
        flow({ 'Github/GetApp': json(connected), 'Github/ListRepos': repos([]) });
        open('/repositories', owner);

        expect(await limitsPanel()).toHaveTextContent('no call to GitHub yet');
    });

    it('shows the App, the installed repos and each one’s setup state', async () => {
        flow({
            'Github/GetApp': json(connected),
            'Github/ListRepos': repos([
                repo('Radiance-Philippines/radiance-pos'),
                repo('Radiance-Philippines/blueprints', { flowFiles: 0, pipelines: 0, lastRunState: '', lastRunAt: '0' }),
                repo('Radiance-Philippines/new-repo', { flowFiles: -1, pipelines: 0, lastEventAt: '0', lastEvent: '', lastRunState: '' }),
            ]),
        });
        open('/repositories', owner);

        expect(await screen.findByText('GitHub App connected')).toBeInTheDocument();
        expect(screen.getByText(/Radiance Flow \(id 4242\)/)).toBeInTheDocument();
        expect(screen.getByRole('link', { name: /install on more repositories/i })).toHaveAttribute(
            'href',
            'https://github.com/apps/radiance-flow/installations/new',
        );
        expect(screen.getByText(/Flow is also using its personal GitHub token/)).toBeInTheDocument();
        expect(screen.queryByText(/github_token_file/)).not.toBeInTheDocument();
        expect(await screen.findByText('Radiance-Philippines/radiance-pos')).toBeInTheDocument();
        expect(screen.getAllByText('Webhook OK').length).toBeGreaterThan(0);
        expect(screen.getAllByText('No .flow folder yet').length).toBeGreaterThan(0);
        expect(screen.getAllByText('No event yet').length).toBeGreaterThan(0);
    });

    it('says what to do when the App is installed on nothing', async () => {
        flow({ 'Github/GetApp': json(connected), 'Github/ListRepos': repos([]) });
        open('/repositories', owner);

        expect(await screen.findByText('The App is not installed on any repository yet')).toBeInTheDocument();
    });

    it('refreshes from GitHub for the owner only', async () => {
        const calls = flow({ 'Github/GetApp': json(connected), 'Github/ListRepos': repos([]), 'Github/Refresh': json({ installations: 1, repos: 2 }) });
        open('/repositories', owner);

        await userEvent.click(await screen.findByRole('button', { name: /refresh from github/i }));
        await waitFor(() => expect(calls.mock.calls.some((c) => String(c[0]).endsWith('Github/Refresh'))).toBe(true));
    });

    it('keeps Refresh off for staff', async () => {
        flow({ 'Github/GetApp': json(connected), 'Github/ListRepos': repos([]) });
        open('/repositories', staff);

        expect(await screen.findByRole('button', { name: /refresh from github/i })).toBeDisabled();
    });

    it('tells the owner the App was created, and why a connect failed', async () => {
        flow({ 'Github/GetApp': json(connected), 'Github/ListRepos': repos([]) });
        open('/repositories?connected=1', owner);
        expect(await screen.findByText('GitHub App created')).toBeInTheDocument();
        document.body.innerHTML = '';
        flow({ 'Github/GetApp': json(none), 'Github/ListRepos': repos([]) });
        open('/repositories?github_error=expired', owner);
        expect(await screen.findByText(/had expired or was already used/)).toBeInTheDocument();
    });

    it('shows the unreachable state when Flow does not answer', async () => {
        flow({});
        open('/repositories', owner);

        expect(await screen.findByText('Flow is unreachable')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument();
    });

    it('shows a refusal of the list and a lack of permission', async () => {
        flow({ 'Github/GetApp': json(connected), 'Github/ListRepos': json({ code: 'internal', message: 'the database is busy' }, 500) });
        open('/repositories', owner);
        expect(await screen.findByText('GitHub App connected')).toBeInTheDocument();
        await waitFor(() => expect(screen.queryByText(/Loading/)).not.toBeInTheDocument());
        document.body.innerHTML = '';
        flow({ 'Github/GetApp': json({ code: 'permission_denied', message: 'no' }, 403), 'Github/ListRepos': repos([]) });
        open('/repositories', staff);
        expect(await screen.findByText('You can’t see this')).toBeInTheDocument();
    });

    it('clicks through to a repo with its pipelines, runs and pull request checks', async () => {
        const detail = {
            repo: repo('Radiance-Philippines/radiance-pos'),
            pipelines: [{ name: 'pos-ci', path: '.flow/ci.yml', sha: 'abcdef1234567', updatedAt: String(Date.now() - 1000) }],
            runs: [{ id: 'R1', pipeline: 'pos-ci', number: '12', state: 'RUN_STATE_FAILED', sha: 'abcdef1234567', createdAt: String(Date.now() - 5000) }],
            pulls: [
                { number: '7', title: 'Add kits', author: 'dev', url: 'https://github.com/x/pull/7', checkState: 'passed', runs: [{ id: 'R2', pipeline: 'pos-ci' }] },
                { number: '8', title: 'Fix tax', author: 'dev', url: 'https://github.com/x/pull/8', checkState: 'failed', runs: [] },
                { number: '9', title: 'Draft idea', author: 'dev', url: 'https://github.com/x/pull/9', checkState: 'none', runs: [] },
            ],
            flowPaths: ['.flow/ci.yml'],
            htmlUrl: 'https://github.com/Radiance-Philippines/radiance-pos',
        };
        flow({
            'Github/GetApp': json(connected),
            'Github/ListRepos': repos([repo('Radiance-Philippines/radiance-pos')]),
            'Github/GetRepo': json(detail),
        });
        open('/repositories', owner);

        await userEvent.click(await screen.findByText('Radiance-Philippines/radiance-pos'));

        expect(await screen.findByText('Pipelines in .flow')).toBeInTheDocument();
        expect(screen.getByText('pos-ci')).toBeInTheDocument();
        expect(screen.getByText('Last runs on the default branch')).toBeInTheDocument();
        expect(screen.getByText('Failed')).toBeInTheDocument();
        expect(screen.getByText(/#7 Add kits/)).toBeInTheDocument();
        expect(screen.getByText('Checks passed')).toBeInTheDocument();
        expect(screen.getByText('Checks failed')).toBeInTheDocument();
        expect(screen.getByText('No Flow run')).toBeInTheDocument();
        expect(within(screen.getByText(/#8 Fix tax/).closest('[data-test="pull-8"]') as HTMLElement).getByText('Checks failed')).toBeInTheDocument();
        expect(screen.getByRole('link', { name: /all repositories/i })).toBeInTheDocument();
    });

    it('shows why the pull requests or .flow could not be read, and an empty .flow', async () => {
        flow({
            'Github/GetApp': json(connected),
            'Github/GetRepo': json({
                repo: repo('Acme/app', { flowFiles: 0, pipelines: 0, lastRunState: '' }),
                pullsError: 'GitHub 502: listing the open pull requests',
                flowError: 'GitHub 502: listing .flow',
            }),
        });
        open('/repositories/Acme/app', owner);

        expect(await screen.findByText('Could not read the pull requests')).toBeInTheDocument();
        expect(screen.getByText('Could not read the .flow folder')).toBeInTheDocument();
        expect(screen.getAllByText('No .flow folder yet').length).toBeGreaterThan(0);
        expect(screen.getByText(/No runs yet/)).toBeInTheDocument();
    });

    it('shows a repo that Flow does not know as Flow’s refusal', async () => {
        flow({ 'Github/GetRepo': json({ code: 'not_found', message: 'repository No/such' }, 404) });
        open('/repositories/No/such', owner);

        expect(await screen.findByText('Flow couldn’t load this')).toBeInTheDocument();
        expect(screen.getByText(/repository No\/such/)).toBeInTheDocument();
    });
});
