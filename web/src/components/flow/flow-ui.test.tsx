import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { Boundary, SecretFields, StateBadge, Unavailable, fDuration } from '@/components/flow/flow-ui';
import { OwnerOnlyNote } from '@/components/owner-only-note';
import { MeProvider } from '@/lib/page-data';

describe('flow-ui', () => {
    it('shows a job state with its words', () => {
        render(<StateBadge state="JOB_STATE_WAITING_APPROVAL" />);
        expect(screen.getByText('Waiting approval')).toBeInTheDocument();
    });

    it('a pending runner waits for approval', () => {
        render(<StateBadge state="RUNNER_STATE_PENDING" runner />);
        expect(screen.getByText('Waiting for approval')).toBeInTheDocument();
    });

    it('Boundary: skeleton while loading, error state with Try again, else the data', () => {
        const { rerender } = render(<Boundary data={undefined}>{() => <p>data</p>}</Boundary>);

        expect(screen.getByLabelText('Loading')).toBeInTheDocument();

        rerender(<Boundary data={{ error: 'x', offline: true }}>{() => <p>data</p>}</Boundary>);
        expect(screen.getByText('Flow is unreachable')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument();

        rerender(<Boundary data={{ x: 1 }}>{() => <p>data</p>}</Boundary>);
        expect(screen.getByText('data')).toBeInTheDocument();
    });

    it('a refusal shows what Flow said; a permission refusal is its own state', () => {
        const { rerender } = render(<Unavailable answer={{ error: 'bad yaml', offline: false }} />);

        expect(screen.getByText('bad yaml')).toBeInTheDocument();

        rerender(<Unavailable answer={{ error: 'no', offline: false, denied: true }} />);
        expect(screen.getByText('You can’t see this')).toBeInTheDocument();
    });

    it('a secret is shown with a warning that it is shown once', () => {
        render(<SecretFields secret={{ title: 't', fields: [{ label: 'Secret', value: 'abc123' }] }} />);
        expect(screen.getByText('Shown only once')).toBeInTheDocument();
        expect(screen.getByText('abc123')).toBeInTheDocument();
    });

    it('formats durations', () => {
        expect(fDuration(250)).toBe('250 ms');
        expect(fDuration(5000)).toBe('5.0 s');
        expect(fDuration(10 * 60_000)).toBe('10 min');
    });

    it('tells staff only the owner can change things, and tells the owner nothing', () => {
        const { rerender, container } = render(
            <MeProvider value={{ name: 'S', role: 'staff' }}>
                <OwnerOnlyNote what="retry jobs" />
            </MeProvider>,
        );

        expect(screen.getByText(/Only the owner can retry jobs/)).toBeInTheDocument();

        rerender(
            <MeProvider value={{ name: 'O', role: 'owner' }}>
                <OwnerOnlyNote what="retry jobs" />
            </MeProvider>,
        );
        expect(container).toBeEmptyDOMElement();
    });
});

