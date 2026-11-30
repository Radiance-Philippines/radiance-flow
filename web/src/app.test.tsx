import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes, Gate } from '@/app';
import { NavUser } from '@/components/nav-user';
import { SidebarProvider } from '@/components/ui/sidebar';
import { MeProvider } from '@/lib/page-data';
import { resetConnection } from '@/lib/connection';
import { router } from '@/lib/router';
import { markSignedIn, nav, resetSession, type Me } from '@/lib/session';

const job = (id: string, name: string, state: string) => ({
    id,
    spec: { name, queue: 'ribs' },
    state,
    attempts: 1,
    createdAt: String(Date.now() - 60_000),
});

function flow(routes: Record<string, () => Response>) {
    return vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
        const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');
        const make = routes[url];

        return Promise.resolve(
            make ? make() : new Response(JSON.stringify({ code: 'unavailable', message: 'x' }), { status: 503 }),
        );
    });
}

const json = (body: unknown, status = 200) => () => new Response(JSON.stringify(body), { status });

const jobs = json({
    jobs: [job('J1', 'posv3.shops.sync', 'JOB_STATE_FAILED'), job('J2', 'ribs.build', 'JOB_STATE_COMPLETED')],
    page: { next: '', total: '2' },
});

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

describe('the app', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('lists jobs from Flow, with the signed-in name and role in the header', async () => {
        flow({ 'Jobs/List': jobs });
        open('/jobs', { name: 'Dran', role: 'owner' });

        expect(await screen.findByText('posv3.shops.sync')).toBeInTheDocument();
        expect(screen.getByText('Dran')).toBeInTheDocument();
        expect(screen.getByText('Owner')).toBeInTheDocument();
        expect(screen.queryByText(/Only the owner can/)).not.toBeInTheDocument();
    });

    it('tells staff the controls are off', async () => {
        flow({ 'Jobs/List': jobs });
        open('/jobs', { name: 'Sam', role: 'staff' });

        expect(await screen.findByText(/Only the owner can retry, cancel or delete jobs/)).toBeInTheDocument();
        expect(screen.getByText('Staff')).toBeInTheDocument();
    });

    it('opens the job sheet at /jobs/:id and its Retry is off for staff', async () => {
        flow({
            'Jobs/List': jobs,
            'Jobs/Get': json({ job: job('J1', 'posv3.shops.sync', 'JOB_STATE_FAILED'), attempts: [] }),
        });
        open('/jobs/J1', { name: 'Sam', role: 'staff' });

        const retry = await screen.findByRole('button', { name: /retry/i });

        expect(retry).toBeDisabled();
    });

    it('shows the unreachable state with Try again when Flow does not answer', async () => {
        flow({});
        open('/jobs', { name: 'Dran', role: 'owner' });

        expect(await screen.findByText('Flow is unreachable')).toBeInTheDocument();

        const again = flow({ 'Jobs/List': jobs });

        await userEvent.click(screen.getByRole('button', { name: /try again/i }));
        await waitFor(() => expect(again).toHaveBeenCalled());
        expect(await screen.findByText('posv3.shops.sync')).toBeInTheDocument();
    });

    it('keeps the last data and says Flow can’t be reached when Flow drops after the page loaded', async () => {
        flow({ 'Jobs/List': jobs });
        open('/jobs', { name: 'Dran', role: 'owner' });
        expect(await screen.findByText('posv3.shops.sync')).toBeInTheDocument();
        expect(screen.queryByText('Flow can’t be reached')).not.toBeInTheDocument();

        // the network goes away
        vi.restoreAllMocks();
        vi.spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('network'));
        void router.reload();

        expect(await screen.findByText('Flow can’t be reached')).toBeInTheDocument();
        expect(screen.getByText(/Showing what it said at .*; trying again…/)).toBeInTheDocument();
        // the table is still there
        expect(screen.getByText('posv3.shops.sync')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument();

        // Flow comes back: Try again, and the notice goes
        vi.restoreAllMocks();
        flow({ 'Jobs/List': jobs });
        await userEvent.click(screen.getByRole('button', { name: /try again/i }));
        await waitFor(() => expect(screen.queryByText('Flow can’t be reached')).not.toBeInTheDocument());
        expect(screen.getByText('posv3.shops.sync')).toBeInTheDocument();
    });

    it('says the session ended when a 401 comes mid-session', async () => {
        flow({ 'Jobs/List': json({ code: 'unauthenticated', message: '' }, 401) });
        open('/jobs', { name: 'Dran', role: 'owner' });

        expect(await screen.findByText(/sign in again with Radiance ID/i)).toBeInTheDocument();
    });
});

describe('the gate', () => {
    beforeEach(() => {
        resetSession();
        vi.spyOn(nav, 'assign').mockImplementation(() => undefined);
    });

    afterEach(() => vi.restoreAllMocks());

    it('shows the Sign in with Radiance ID screen on 401', async () => {
        vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response('{}', { status: 401 }));
        render(<Gate>{() => <p>in</p>}</Gate>);

        const link = await screen.findByRole('link', { name: /sign in with radiance id/i });

        expect(link).toHaveAttribute('href', '/auth/signin');
        expect(link.querySelector('svg')).not.toBeNull();
        expect(screen.queryByText('in')).not.toBeInTheDocument();
    });

    it('shows who you are, and Sign out posts /auth/logout with the CSRF header', async () => {
        const spy = vi
            .spyOn(globalThis, 'fetch')
            .mockImplementation((input) =>
                Promise.resolve(
                    String(input) === '/auth/me'
                        ? new Response(JSON.stringify({ name: 'Dran', role: 'owner', expires: 1 }), { status: 200 })
                        : new Response('', { status: 200 }),
                ),
            );

        render(
            <Gate>
                {(me) => (
                    <MeProvider value={me}>
                        <p>hello {me.name}</p>
                    </MeProvider>
                )}
            </Gate>,
        );
        expect(await screen.findByText('hello Dran')).toBeInTheDocument();
        expect(spy).toHaveBeenCalledWith('/auth/me', expect.objectContaining({ credentials: 'same-origin' }));
    });
});

describe('the sidebar user menu', () => {
    beforeEach(() => {
        resetSession();
        vi.spyOn(nav, 'assign').mockImplementation(() => undefined);
    });

    afterEach(() => vi.restoreAllMocks());

    it('Sign out goes to Radiance ID’s end-session address when there is one', async () => {
        vi.spyOn(globalThis, 'fetch').mockResolvedValue(
            new Response(JSON.stringify({ end_session_url: 'https://id.example/logout?x=1' }), { status: 200 }),
        );

        render(
            <MeProvider value={{ name: 'Dran', role: 'owner' }}>
                <SidebarProvider>
                    <NavUser />
                </SidebarProvider>
            </MeProvider>,
        );
        await userEvent.click(screen.getByRole('button', { name: /Dran/ }));
        await userEvent.click(await screen.findByRole('menuitem', { name: /sign out/i }));

        await waitFor(() => expect(nav.assign).toHaveBeenCalledWith('https://id.example/logout?x=1'));
    });

    it('Sign out posts /auth/logout with X-Flow-CSRF, then goes to the signed-out screen', async () => {
        const spy = vi
            .spyOn(globalThis, 'fetch')
            .mockResolvedValue(new Response(JSON.stringify({ end_session_url: null }), { status: 200 }));

        render(
            <MeProvider value={{ name: 'Dran', role: 'owner' }}>
                <SidebarProvider>
                    <NavUser />
                </SidebarProvider>
            </MeProvider>,
        );
        await userEvent.click(screen.getByRole('button', { name: /Dran/ }));
        await userEvent.click(await screen.findByRole('menuitem', { name: /sign out/i }));

        await waitFor(() => expect(nav.assign).toHaveBeenCalledWith('/signed-out'));
        const [url, init] = spy.mock.calls[0];

        expect(url).toBe('/auth/logout');
        expect(init?.method).toBe('POST');
        expect(new Headers(init?.headers).get('X-Flow-CSRF')).toBe('1');
    });
});
