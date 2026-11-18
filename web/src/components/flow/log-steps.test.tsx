import { configure, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { groupState, LogSteps } from '@/components/flow/log-steps';
import { parseGroups, type LogGroup } from '@/lib/log-groups';

configure({ testIdAttribute: 'data-test' });

const LOG =
    '::group::Set up job\nRunner: a\n::endgroup::\n::group::Checkout\nok\n› done in 1.2 s\n::endgroup::\n::group::Test\nrunning\nFAIL x\n';

describe('log steps', () => {
    it('state of a group: closed done; open runs while the job runs; open fails when the job failed', () => {
        const [open, closed] = [
            parseGroups('::group::a\nx\n')[0],
            parseGroups('::group::a\nx\n::endgroup::\n')[0],
        ] as LogGroup[];

        expect(groupState(closed, 'running')).toBe('done');
        expect(groupState(open, 'running')).toBe('running');
        expect(groupState(open, 'failed')).toBe('failed');
        expect(groupState(open, 'done')).toBe('done');
    });

    it('a failed job: Set up job stays, rows for every group, the failed one opens itself', () => {
        render(<LogSteps text={LOG} status="failed" />);

        expect(screen.getByTestId('setup-step')).toBeInTheDocument();

        const rows = screen.getAllByTestId('log-step');

        expect(rows.map((r) => r.getAttribute('data-state'))).toEqual(['done', 'failed']);
        expect(rows[0]).not.toHaveAttribute('open');
        expect(rows[1]).toHaveAttribute('open');
        expect(screen.getByTestId('log-step-duration')).toHaveTextContent('1.2 s');
        expect(screen.queryByText(/done in/)).not.toBeInTheDocument();
    });

    it('a running job: the open group spins and stays collapsed', () => {
        render(<LogSteps text={LOG} status="running" />);

        const rows = screen.getAllByTestId('log-step');

        expect(rows[1]).toHaveAttribute('data-state', 'running');
        expect(rows[1]).not.toHaveAttribute('open');
    });
});
