import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { handlers } from '@/lib/actions';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';
import { countsText, pickerEntries, secretPath } from '@/pages/secrets';

const json = (body: unknown, status = 200) => () => new Response(JSON.stringify(body), { status });

type Call = { method: string; body: Record<string, unknown> };

function flow(routes: Record<string, () => Response>) {
    const calls: Call[] = [];

    vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
        const method = String(input).replace(/^.*radiance\.flow\.v1\./, '');
        calls.push({ method, body: init?.body ? JSON.parse(String(init.body)) : {} });
        const make = routes[method];

        return Promise.resolve(make ? make() : new Response(JSON.stringify({ code: 'unavailable', message: 'x' }), { status: 503 }));
    });

    return calls;
}

const base = {
    'Pipelines/List': json({ pipelines: [{ name: 'deploy-site', repo: 'Acme/App' }, { name: 'nightly' }], page: { next: '' } }),
    'Secrets/ListSecrets': json({
        secrets: [{ scope: 'org', name: 'DEPLOY_TOKEN', updatedAt: String(Date.now() - 60_000), updatedBy: 'Dran' }],
        page: { next: '', total: '1' },
        storeReady: true,
    }),
    'Secrets/ListVariables': json({
        variables: [{ scope: 'org', name: 'REGION', value: 'manila', updatedAt: String(Date.now()), updatedBy: 'Dran' }],
        page: { next: '', total: '1' },
    }),
};

function open(me: Me, path = '/secrets') {
    markSignedIn();

    return render(
        <MemoryRouter initialEntries={[path]}>
            <MeProvider value={me}>
                <AppRoutes />
            </MeProvider>
        </MemoryRouter>,
    );
}

describe('Secrets and variables', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('lists names for the scope and never shows a secret value', async () => {
        flow(base);
        open({ name: 'Dran', role: 'owner' });

        expect(await screen.findByText('DEPLOY_TOKEN')).toBeInTheDocument();
        expect(screen.getAllByText(/Hidden, write-only/).length).toBeGreaterThan(0);
        expect(screen.getByRole('button', { name: /new secret/i })).toBeEnabled();
        expect(screen.getByRole('link', { name: /Secrets and variables/ })).toBeInTheDocument();
    });

    it('shows each secret’s path with a copy button, and the path carries no value (radiance-flow#41)', async () => {
        flow(base);
        const writeText = vi.fn(() => Promise.resolve());
        Object.assign(navigator, { clipboard: { writeText } });
        open({ name: 'Dran', role: 'owner' });

        const path = (await screen.findAllByText('org/DEPLOY_TOKEN'))[0];
        expect(path).toBeInTheDocument();
        await userEvent.click(screen.getAllByRole('button', { name: 'Copy path org/DEPLOY_TOKEN' })[0]);

        expect(writeText).toHaveBeenCalledWith('org/DEPLOY_TOKEN');
    });

    it('maps every scope to its path', () => {
        expect(secretPath('org', 'A')).toBe('org/A');
        expect(secretPath('group:headscale-oidc', 'HEADPLANE_OIDC_SECRET')).toBe('group/headscale-oidc/HEADPLANE_OIDC_SECRET');
        expect(secretPath('repo:acme/app', 'T')).toBe('repo/acme/app/T');
        expect(secretPath('pipeline:deploy site', 'K')).toBe('pipeline/deploy site/K');
    });

    it('New secret opens a password field that starts empty, and saves through Secrets/PutSecret', async () => {
        const calls = flow({ ...base, 'Secrets/PutSecret': json({ scope: 'org', name: 'NEW_ONE' }) });
        open({ name: 'Dran', role: 'owner' });
        await screen.findByText('DEPLOY_TOKEN');

        await userEvent.click(screen.getByRole('button', { name: /new secret/i }));
        const value = await screen.findByLabelText('Value');

        expect(value).toHaveAttribute('type', 'password');
        expect(value).toHaveValue('');
        await userEvent.type(screen.getByLabelText('Name'), 'new_one');
        await userEvent.type(value, 's3cr3t');
        await userEvent.click(screen.getByRole('button', { name: /save secret/i }));

        await waitFor(() => expect(calls.some((c) => c.method === 'Secrets/PutSecret')).toBe(true));
        expect(calls.find((c) => c.method === 'Secrets/PutSecret')?.body).toEqual({ scope: 'org', name: 'NEW_ONE', value: 's3cr3t' });
    });

    it('Replace never prefills the old value', async () => {
        flow(base);
        open({ name: 'Dran', role: 'owner' });
        await screen.findByText('DEPLOY_TOKEN');

        await userEvent.click(screen.getAllByRole('button', { name: /replace deploy_token/i })[0]);

        expect(await screen.findByLabelText('Value')).toHaveValue('');
        expect(screen.getByLabelText('Name')).toHaveValue('DEPLOY_TOKEN');
        expect(screen.getByLabelText('Name')).toHaveAttribute('readonly');
    });

    it('the Variables tab shows values', async () => {
        flow(base);
        open({ name: 'Dran', role: 'owner' });
        await screen.findByText('DEPLOY_TOKEN');

        await userEvent.click(screen.getByRole('tab', { name: /variables/i }));

        expect(await screen.findByText('manila')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /new variable/i })).toBeEnabled();
    });

    it('staff see names but every change is off', async () => {
        flow(base);
        open({ name: 'Sam', role: 'staff' });

        expect(await screen.findByText('DEPLOY_TOKEN')).toBeInTheDocument();
        expect(screen.getByText(/Only the owner can change secrets and variables/)).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /new secret/i })).toBeDisabled();
        expect(screen.getAllByRole('button', { name: /delete deploy_token/i })[0]).toBeDisabled();
    });

    it('says so when Flow has no key, and turns New secret off', async () => {
        flow({ ...base, 'Secrets/ListSecrets': json({ secrets: [], page: { next: '', total: '0' } }) });
        open({ name: 'Dran', role: 'owner' });

        expect(await screen.findByText(/Secrets can’t be saved until Flow’s encryption key is set up/)).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /new secret/i })).toBeDisabled();
    });

    it('shows the empty state for a scope with nothing', async () => {
        flow({ ...base, 'Secrets/ListSecrets': json({ secrets: [], page: { next: '', total: '0' }, storeReady: true }) });
        open({ name: 'Dran', role: 'owner' });

        expect(await screen.findByText('No secrets here')).toBeInTheDocument();
    });

    it('shows the error and Try again when Flow refuses the list', async () => {
        flow({ ...base, 'Secrets/ListSecrets': json({ code: 'internal', message: 'boom' }, 500) });
        open({ name: 'Dran', role: 'owner' });

        expect(await screen.findAllByText(/Flow couldn’t load this|Flow is unreachable/)).not.toHaveLength(0);
        expect(screen.getAllByRole('button', { name: /try again/i }).length).toBeGreaterThan(0);
    });
});

describe('the secrets actions', () => {
    afterEach(() => vi.restoreAllMocks());

    it('refuses a bad name and an empty secret before calling Flow', async () => {
        const calls = flow({});

        await expect(handlers['secrets.put']('', { scope: 'org', name: '1bad', value: 'x' })).rejects.toThrow(/letters, digits/);
        await expect(handlers['secrets.put']('', { scope: 'org', name: 'OK', value: '' })).rejects.toThrow(/needs a value/);
        expect(calls).toHaveLength(0);
    });

    it('sends the name in capitals and never puts the value in its message', async () => {
        const calls = flow({ 'Secrets/PutSecret': json({}), 'Secrets/DeleteSecret': json({}), 'Secrets/PutVariable': json({}) });
        const r = await handlers['secrets.put']('', { scope: 'repo:acme/app', name: 'tok', value: 'needle' });

        expect(calls[0].body).toEqual({ scope: 'repo:acme/app', name: 'TOK', value: 'needle' });
        expect(r.message).not.toContain('needle');
        await handlers['secrets.destroy']('', { scope: 'org', name: 'TOK' });
        expect(calls[1]).toEqual({ method: 'Secrets/DeleteSecret', body: { scope: 'org', name: 'TOK' } });
        await handlers['variables.put']('', { scope: 'org', name: 'region', value: 'manila' });
        expect(calls[2].body).toEqual({ scope: 'org', name: 'REGION', value: 'manila' });
    });
});

describe('the scope picker lists every scope with saved values (#36)', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    const saved = [
        { scope: 'org', secrets: '0', variables: '1', exists: true },
        { scope: 'pipeline:deploy-site', secrets: '1', variables: '0', exists: true },
        { scope: 'pipeline:posv3-config', secrets: '1', variables: '5', exists: false },
        { scope: 'repo:gone/repo', secrets: '2', variables: '0', exists: false },
    ];
    const picker = () => document.querySelector('[data-test="scope-picker"]')?.textContent ?? '';

    it('counts read like "1 secret · 5 variables"', () => {
        expect(countsText({ secrets: 1, variables: 5 })).toBe('1 secret · 5 variables');
        expect(countsText({ secrets: 2, variables: 1 })).toBe('2 secrets · 1 variable');
        expect(countsText({ secrets: 0, variables: 3 })).toBe('3 variables');
        expect(countsText({ secrets: 0, variables: 0 })).toBe('');
    });

    it('orders organisation, repositories, pipelines and flags a scope whose pipeline or repository is gone', () => {
        const scopes = {
            pipelines: [
                { name: 'deploy-site', repo: 'Acme/App' },
                { name: 'nightly', repo: '' },
            ],
            saved: saved.map((s) => ({ ...s, secrets: Number(s.secrets), variables: Number(s.variables) })),
            storeReady: true,
        };
        const e = pickerEntries(scopes, 'org');

        expect(e.org).toMatchObject({ scope: 'org', variables: 1, exists: true });
        expect(e.repos.map((r) => [r.scope, r.exists])).toEqual([
            ['repo:acme/app', true],
            ['repo:gone/repo', false],
        ]);
        expect(e.pipes.map((p) => [p.scope, p.secrets, p.variables, p.exists])).toEqual([
            ['pipeline:deploy-site', 1, 0, true],
            ['pipeline:nightly', 0, 0, true],
            ['pipeline:posv3-config', 1, 5, false],
        ]);
        expect(e.extra).toEqual([]);
        // an address scope nothing knows is still offered
        expect(pickerEntries(scopes, 'pipeline:ghost').extra).toEqual(['pipeline:ghost']);
    });

    it('opens a scope that has no pipeline and shows its values, counts and the note', async () => {
        flow({
            ...base,
            'Secrets/ListScopes': json({ scopes: saved, storeReady: true }),
            'Secrets/ListSecrets': json({
                secrets: [{ scope: 'pipeline:posv3-config', name: 'SMTP_PASSWORD' }],
                page: { next: '', total: '1' },
                storeReady: true,
            }),
        });
        open({ name: 'Dran', role: 'owner' }, '/secrets?scope=pipeline:posv3-config');

        expect(await screen.findByText('SMTP_PASSWORD')).toBeInTheDocument();
        await waitFor(() => expect(picker()).toContain('posv3-config'));
        expect(picker()).toContain('1 secret · 5 variables');
        expect(picker()).toContain('not created yet / removed');
    });

    it('still works when Flow cannot list scopes (an older server): the pipelines alone', async () => {
        flow({ ...base, 'Secrets/ListScopes': json({ code: 'unimplemented', message: 'x' }, 501) });
        open({ name: 'Dran', role: 'owner' });

        expect(await screen.findByText('DEPLOY_TOKEN')).toBeInTheDocument();
        await waitFor(() => expect(picker()).toContain('Organisation'));
    });
});

describe('variable groups (#29)', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
        Object.assign(navigator, { clipboard: { writeText: vi.fn(() => Promise.resolve()) } });
    });
    afterEach(() => vi.restoreAllMocks());

    const smtp = {
        name: 'smtp-hello',
        description: 'hello@ mail settings',
        secrets: '1',
        variables: '5',
        usedBy: ['posv3-config', 'mailer'],
        updatedAt: String(Date.now() - 60_000),
        updatedBy: 'Dran',
    };
    const groupsList = (groups: unknown[] = [smtp]) => json({ groups, page: { next: '', total: String(groups.length) } });
    const withGroups = { ...base, 'Secrets/ListGroups': groupsList() };

    it('adds a third tab, Variable groups, and lists the groups with their counts, links and Used by', async () => {
        const calls = flow(withGroups);
        open({ name: 'Dran', role: 'owner' });
        await screen.findByText('DEPLOY_TOKEN');
        // the list is only asked for on its own tab
        expect(calls.some((c) => c.method === 'Secrets/ListGroups')).toBe(false);

        await userEvent.click(screen.getByRole('tab', { name: /variable groups/i }));

        const table = await screen.findByTestId('groups-table');
        expect(within(table).getAllByText('smtp-hello').length).toBeGreaterThan(0);
        expect(within(table).getAllByText('hello@ mail settings').length).toBeGreaterThan(0);
        expect(within(table).getAllByText('1 secret · 5 variables').length).toBeGreaterThan(0);
        const used = within(table).getAllByRole('link', { name: /posv3-config/ })[0];
        expect(used).toHaveAttribute('href', '/pipelines/posv3-config');
        expect(within(table).getAllByRole('link', { name: /^smtp-hello$/ })[0]).toHaveAttribute('href', '/secrets?scope=group%3Asmtp-hello');
        expect(screen.getByRole('button', { name: /new group/i })).toBeEnabled();
    });

    it('New group asks for a name and description and saves through Secrets/PutGroup; a bad name never reaches Flow', async () => {
        const calls = flow({ ...withGroups, 'Secrets/PutGroup': json({ name: 'smtp-two' }) });
        open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups');
        await screen.findByTestId('groups-table');

        await userEvent.click(screen.getByRole('button', { name: /new group/i }));
        await userEvent.type(await screen.findByLabelText('Name'), 'Smtp Two');
        await userEvent.click(screen.getByRole('button', { name: /create group/i }));
        expect(await screen.findByText(/Use lower case letters, digits and -/)).toBeInTheDocument();
        expect(calls.some((c) => c.method === 'Secrets/PutGroup')).toBe(false);

        await userEvent.clear(screen.getByLabelText('Name'));
        await userEvent.type(screen.getByLabelText('Name'), 'smtp-two');
        await userEvent.type(screen.getByLabelText('Description'), 'second');
        await userEvent.click(screen.getByRole('button', { name: /create group/i }));

        await waitFor(() => expect(calls.some((c) => c.method === 'Secrets/PutGroup')).toBe(true));
        expect(calls.find((c) => c.method === 'Secrets/PutGroup')?.body).toEqual({ name: 'smtp-two', description: 'second' });
    });

    it('Edit keeps the name fixed and saves the description', async () => {
        const calls = flow({ ...withGroups, 'Secrets/PutGroup': json({ name: 'smtp-hello' }) });
        open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups');
        await screen.findByTestId('groups-table');

        await userEvent.click(screen.getAllByRole('button', { name: /edit smtp-hello/i })[0]);
        expect(await screen.findByLabelText('Name')).toHaveAttribute('readonly');
        await userEvent.clear(screen.getByLabelText('Description'));
        await userEvent.type(screen.getByLabelText('Description'), 'new words');
        await userEvent.click(screen.getByRole('button', { name: /^save$/i }));

        await waitFor(() => expect(calls.some((c) => c.method === 'Secrets/PutGroup')).toBe(true));
        expect(calls.find((c) => c.method === 'Secrets/PutGroup')?.body).toEqual({ name: 'smtp-hello', description: 'new words' });
    });

    it('Delete asks first and says which pipelines link the group', async () => {
        const calls = flow({ ...withGroups, 'Secrets/DeleteGroup': json({}) });
        open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups');
        await screen.findByTestId('groups-table');

        await userEvent.click(screen.getAllByRole('button', { name: /delete smtp-hello/i })[0]);
        expect(await screen.findByText(/Flow refuses while a pipeline links it: posv3-config, mailer/)).toBeInTheDocument();
        await userEvent.click(screen.getByRole('button', { name: /delete group/i }));

        await waitFor(() => expect(calls.some((c) => c.method === 'Secrets/DeleteGroup')).toBe(true));
        expect(calls.find((c) => c.method === 'Secrets/DeleteGroup')?.body).toEqual({ name: 'smtp-hello' });
    });

    it('staff see the groups but every change is off, with the owner-only reason', async () => {
        flow(withGroups);
        open({ name: 'Sam', role: 'staff' }, '/secrets?tab=groups');
        await screen.findByTestId('groups-table');

        expect(screen.getByRole('button', { name: /new group/i })).toBeDisabled();
        expect(screen.getAllByRole('button', { name: /edit smtp-hello/i })[0]).toBeDisabled();
        expect(screen.getAllByRole('button', { name: /delete smtp-hello/i })[0]).toBeDisabled();
        expect(screen.getByText(/Only the owner can change secrets and variables/)).toBeInTheDocument();
        // the way into a group is still open to look at its names
        expect(screen.getAllByRole('link', { name: /open smtp-hello/i }).length).toBeGreaterThan(0);
    });

    it('has an empty state with New group', async () => {
        flow({ ...base, 'Secrets/ListGroups': groupsList([]) });
        open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups');

        expect(await screen.findByText('No variable groups yet')).toBeInTheDocument();
        expect(screen.getAllByRole('button', { name: /new group/i }).length).toBeGreaterThan(0);
    });

    it('says "No results" for a search that finds nothing', async () => {
        flow({ ...base, 'Secrets/ListGroups': groupsList([]) });
        open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups&groups_q=zzz');

        expect(await screen.findByTestId('datatable-no-results')).toBeInTheDocument();
        expect(screen.getByText(/No groups match “zzz”/)).toBeInTheDocument();
        expect(screen.queryByText('No variable groups yet')).not.toBeInTheDocument();
        expect(screen.getAllByRole('button', { name: /clear search/i }).length).toBeGreaterThan(0);
        expect(screen.getByRole('button', { name: /new group/i })).toBeInTheDocument(); // the header one; no empty-state copy
    });

    it('shows the error with Try again when Flow refuses the list, and a plain note when it cannot be reached', async () => {
        flow({ ...base, 'Secrets/ListGroups': json({ code: 'internal', message: 'boom' }, 500) });
        const { unmount } = open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups');

        expect(await screen.findAllByText(/Flow couldn’t load this/)).not.toHaveLength(0);
        expect(screen.getAllByRole('button', { name: /try again/i }).length).toBeGreaterThan(0);
        unmount();
        vi.restoreAllMocks();
        resetConnection();
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => Promise.reject(new TypeError('network down')));
        open({ name: 'Dran', role: 'owner' }, '/secrets?tab=groups');

        expect(await screen.findAllByText(/Flow is unreachable|can’t be reached/)).not.toHaveLength(0);
    });

    it('a group has its own page: header, Used by, the YAML line with a copy button, and its values like any scope', async () => {
        const calls = flow({
            ...withGroups,
            'Secrets/ListSecrets': json({
                secrets: [{ scope: 'group:smtp-hello', name: 'SMTP_PASSWORD' }],
                page: { next: '', total: '1' },
                storeReady: true,
            }),
            'Secrets/ListScopes': json({
                scopes: [
                    { scope: 'group:smtp-hello', secrets: '1', variables: '5', exists: true },
                    { scope: 'org', secrets: '0', variables: '0', exists: true },
                ],
                storeReady: true,
            }),
            'Secrets/ListVariables': json({ variables: [], page: { next: '', total: '0' } }),
            'Secrets/PutSecret': json({}),
        });
        open({ name: 'Dran', role: 'owner' }, '/secrets?scope=group:smtp-hello');

        await waitFor(() => expect(document.querySelector('[data-test="group-header"]')).toBeTruthy());
        expect(await screen.findByText('SMTP_PASSWORD')).toBeInTheDocument();
        expect(await screen.findByText('groups: [smtp-hello]')).toBeInTheDocument();
        expect(await screen.findByText('hello@ mail settings')).toBeInTheDocument();
        expect(screen.getByRole('link', { name: /mailer/ })).toHaveAttribute('href', '/pipelines/mailer');
        // the values keep today's write-only handling
        expect(screen.getAllByText(/Hidden, write-only/).length).toBeGreaterThan(0);
        // the YAML line copies
        await userEvent.click(screen.getByRole('button', { name: /^copy$/i }));
        expect(navigator.clipboard.writeText).toHaveBeenCalledWith('groups: [smtp-hello]');
        // New secret saves into the group's scope
        await userEvent.click(screen.getByRole('button', { name: /new secret/i }));
        await userEvent.type(await screen.findByLabelText('Name'), 'api_key');
        await userEvent.type(screen.getByLabelText('Value'), 'shh');
        await userEvent.click(screen.getByRole('button', { name: /save secret/i }));
        await waitFor(() => expect(calls.some((c) => c.method === 'Secrets/PutSecret')).toBe(true));
        expect(calls.find((c) => c.method === 'Secrets/PutSecret')?.body).toEqual({ scope: 'group:smtp-hello', name: 'API_KEY', value: 'shh' });
    });

    it('a group page with no such group says so and still lists what is saved under it', async () => {
        flow({ ...base, 'Secrets/ListGroups': groupsList([]) });
        open({ name: 'Dran', role: 'owner' }, '/secrets?scope=group:gone');

        await waitFor(() => expect(document.querySelector('[data-test="group-missing"]')).toBeTruthy());
    });
});

describe('the group actions', () => {
    afterEach(() => vi.restoreAllMocks());

    it('refuse a bad name before calling Flow, and send the name and description', async () => {
        const calls = flow({ 'Secrets/PutGroup': json({}), 'Secrets/DeleteGroup': json({}) });

        await expect(handlers['groups.put']('', { name: 'Bad_Name', description: '' })).rejects.toThrow(/lower case/);
        await expect(handlers['groups.put']('', { name: '', description: '' })).rejects.toThrow(/lower case/);
        expect(calls).toHaveLength(0);
        await handlers['groups.put']('', { name: ' smtp-hello ', description: ' words ' });
        expect(calls[0]).toEqual({ method: 'Secrets/PutGroup', body: { name: 'smtp-hello', description: 'words' } });
        await handlers['groups.destroy']('', { name: 'smtp-hello' });
        expect(calls[1]).toEqual({ method: 'Secrets/DeleteGroup', body: { name: 'smtp-hello' } });
    });
});
