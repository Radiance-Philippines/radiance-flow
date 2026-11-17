import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { SetupStep, splitSetup } from '@/components/flow/setup-step';

const LOG =
    '::group::Set up job\nRunner: ribs02-a\nRunner kind: machine\nHost: ribs02\nOS: Ubuntu 24.04.1 LTS\nLabels: ribs02, linux\nRunner version: 0.4.0\nQueue: default\nJob: demo.a\nAttempt: 1 of 5\nWaited: 2.5 s\nFlow version: 0.4.0\n::endgroup::\nhello\nworld\n';

describe('Set up job', () => {
    it('splits the section from the runner’s own log', () => {
        const { setup, rest } = splitSetup(LOG);

        expect(setup?.runner).toBe('ribs02-a');
        expect(setup?.rows).toContainEqual(['OS', 'Ubuntu 24.04.1 LTS']);
        expect(setup?.rows).toContainEqual(['Waited', '2.5 s']);
        expect(rest).toBe('hello\nworld\n');
    });

    it('a log without the section, or an unfinished one, is left alone', () => {
        expect(splitSetup('plain\n')).toEqual({ setup: null, rest: 'plain\n' });
        expect(splitSetup(null)).toEqual({ setup: null, rest: '' });

        const open = '::group::Set up job\nRunner: x\n';

        expect(splitSetup(open)).toEqual({ setup: null, rest: open });
    });

    it('is one collapsed step that opens on a click', () => {
        const { setup } = splitSetup(LOG);

        render(<SetupStep info={setup!} />);

        const step = screen.getByText('Set up job').closest('details')!;

        expect(step).not.toHaveAttribute('open');
        expect(screen.getByText('on ribs02-a · waited 2.5 s')).toBeInTheDocument();

        fireEvent.click(screen.getByText('Set up job'));
        step.setAttribute('open', '');
        expect(screen.getByText('Ubuntu 24.04.1 LTS')).toBeInTheDocument();
        expect(screen.getByText('Labels')).toBeInTheDocument();
    });
});
