import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { AppDrawer } from '@/components/app-drawer';
import { APPS } from '@/lib/apps';

async function openDrawer() {
    const user = userEvent.setup();

    render(<AppDrawer />);

    const button = screen.getByRole('button', { name: 'Apps' });

    await user.click(button);

    const toolbar = await screen.findByRole('toolbar', { name: 'Radiance apps' });

    return { user, button, toolbar };
}

describe('the app drawer', () => {
    it('keeps the three apps in one list, in order', () => {
        expect(APPS.map((a) => [a.label, a.href])).toEqual([
            ['Admin', 'https://admin.radianceph.com/'],
            ['Flow', 'https://flow.radianceph.com/'],
            ['Board', 'https://board.radianceph.com/'],
        ]);
    });

    it('shows three tiles in order, the other two as links to their apps', async () => {
        const { toolbar } = await openDrawer();
        const tiles = Array.from(toolbar.querySelectorAll<HTMLElement>('[data-app]'));

        expect(tiles.map((t) => t.textContent)).toEqual(['Admin', 'Flow', 'Board']);
        expect(screen.getByRole('link', { name: 'Admin' })).toHaveAttribute('href', 'https://admin.radianceph.com/');
        expect(screen.getByRole('link', { name: 'Board' })).toHaveAttribute('href', 'https://board.radianceph.com/');
        expect(screen.getByRole('link', { name: 'Admin' })).not.toHaveAttribute('target');
    });

    it('marks the current app and does not make it a link', async () => {
        const { toolbar } = await openDrawer();
        const flow = toolbar.querySelector<HTMLElement>('[data-app="flow"]')!;

        expect(flow).toHaveAttribute('aria-current', 'page');
        expect(flow.tagName).not.toBe('A');
        expect(flow).not.toHaveAttribute('href');
        expect(screen.queryByRole('link', { name: 'Flow' })).not.toBeInTheDocument();
        expect(toolbar.querySelectorAll('[aria-current]')).toHaveLength(1);
    });

    it('opens with Enter and Space from the keyboard', async () => {
        const user = userEvent.setup();

        render(<AppDrawer />);
        screen.getByRole('button', { name: 'Apps' }).focus();
        await user.keyboard('{Enter}');
        expect(await screen.findByRole('toolbar', { name: 'Radiance apps' })).toBeInTheDocument();
        await user.keyboard('{Escape}');
        await waitFor(() => expect(screen.queryByRole('toolbar')).not.toBeInTheDocument());
        await user.keyboard(' ');
        expect(await screen.findByRole('toolbar', { name: 'Radiance apps' })).toBeInTheDocument();
    });

    it('closes on Escape and gives focus back to the button', async () => {
        const { user, button } = await openDrawer();

        await user.keyboard('{Escape}');
        await waitFor(() => expect(screen.queryByRole('toolbar')).not.toBeInTheDocument());
        expect(button).toHaveFocus();
    });

    it('moves between the tiles with the arrow keys, with one tab stop', async () => {
        const { user, toolbar } = await openDrawer();
        const tile = (id: string) => toolbar.querySelector<HTMLElement>(`[data-app="${id}"]`)!;

        await act(async () => tile('admin').focus());
        expect(tile('admin')).toHaveFocus();
        await user.keyboard('{ArrowRight}');
        expect(tile('flow')).toHaveFocus();
        await user.keyboard('{ArrowRight}');
        expect(tile('board')).toHaveFocus();
        await user.keyboard('{ArrowLeft}');
        expect(tile('flow')).toHaveFocus();
        await user.keyboard('{Home}');
        expect(tile('admin')).toHaveFocus();
        await user.keyboard('{End}');
        expect(tile('board')).toHaveFocus();
        expect(toolbar.querySelectorAll('[data-app][tabindex="0"]')).toHaveLength(1);
    });
});
