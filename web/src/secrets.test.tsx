import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { handlers } from '@/lib/actions';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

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
