import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App, AppRoutes } from '@/app';
import { NAV_ITEMS } from '@/components/app-sidebar';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { resetSession } from '@/lib/session';

function open(path: string) {
    vi.spyOn(globalThis, 'fetch').mockImplementation(() =>
        Promise.resolve(new Response(JSON.stringify({ code: 'unavailable', message: 'x' }), { status: 503 })),
    );

    return render(
        <MemoryRouter initialEntries={[path]}>
            <MeProvider value={{ name: 'Dran', role: 'owner' }}>
                <AppRoutes />
            </MeProvider>
        </MemoryRouter>,
    );
}

const mobile = vi.hoisted(() => ({ on: false }));

vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => mobile.on }));

const phone = (on: boolean) => {
    mobile.on = on;
};

const sidebar = () => document.querySelector<HTMLElement>('[data-slot="sidebar"]')!;

describe('the side navigation', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
        document.cookie = 'sidebar_state=; path=/; max-age=0';
    });
    afterEach(() => {
        vi.restoreAllMocks();
        phone(false);
    });

    it('has every screen as a link with an icon, in the old tab order', () => {
        open('/jobs');
        const nav = screen.getByRole('navigation', { name: 'Flow' });
        const links = within(nav).getAllByRole('link');

        expect(NAV_ITEMS.map((i) => i.title)).toEqual([
            'Overview',
            'Jobs',
            'Pipelines',
            'Repositories',
            'Schedules',
            'Webhooks',
            'Alerts',
            'Secrets and variables',
            'Events',
            'Runners',
            'Live lines',
        ]);
        for (const item of NAV_ITEMS) {
            const a = links.find((l) => l.textContent === item.title)!;

            expect(a).toHaveAttribute('href', item.href);
            expect(a.querySelector('svg')).not.toBeNull();
        }
    });

    it('marks the current screen with aria-current, and a run belongs to Pipelines', () => {
        open('/runs/R1');
        const nav = screen.getByRole('navigation', { name: 'Flow' });
        const current = within(nav)
            .getAllByRole('link')
            .filter((l) => l.getAttribute('aria-current') === 'page');

        expect(current.map((l) => l.textContent)).toEqual(['Pipelines']);
    });

    it('keeps the brand, the user with role and the Apps button', () => {
        open('/');
        expect(screen.getAllByText('Radiance Flow').length).toBeGreaterThan(0);
        expect(screen.getByText('Dran')).toBeInTheDocument();
        expect(screen.getByText('Owner')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Apps' })).toBeInTheDocument();
    });

    it('the toggle collapses to icons and the state is remembered', async () => {
        open('/');
        expect(sidebar()).toHaveAttribute('data-state', 'expanded');
        await userEvent.click(screen.getByRole('button', { name: 'Toggle sidebar' }));
        expect(sidebar()).toHaveAttribute('data-state', 'collapsed');
        expect(document.cookie).toContain('sidebar_state=false');
    });

    it('starts collapsed when it was left collapsed', () => {
        document.cookie = 'sidebar_state=false; path=/';
        open('/');
        expect(sidebar()).toHaveAttribute('data-state', 'collapsed');
    });

    it('on a phone the toggle opens the sheet with the same links', async () => {
        phone(true);
        open('/');
        expect(screen.queryByRole('navigation', { name: 'Flow' })).not.toBeInTheDocument();
        await userEvent.click(screen.getByRole('button', { name: 'Toggle sidebar' }));
        const nav = await screen.findByRole('navigation', { name: 'Flow' });

        expect(within(nav).getAllByRole('link')).toHaveLength(NAV_ITEMS.length);
        await waitFor(() =>
            expect(within(nav).getByRole('link', { name: 'Overview' })).toHaveAttribute('aria-current', 'page'),
        );
    });

    it('the signed-out screen has no sidebar', async () => {
        vi.spyOn(globalThis, 'fetch').mockResolvedValue(new Response('', { status: 401 }));
        render(<App />);
        expect(await screen.findByText('You are signed out')).toBeInTheDocument();
        expect(document.querySelector('[data-slot="sidebar"]')).toBeNull();
        expect(screen.queryByRole('button', { name: 'Toggle sidebar' })).not.toBeInTheDocument();
    });
});
