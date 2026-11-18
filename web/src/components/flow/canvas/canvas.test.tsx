import { configure, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useRef, useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { CanvasEditor } from '@/components/flow/canvas/canvas-editor';
import { Palette } from '@/components/flow/canvas/palette';
import { RunCanvas, RunHistory } from '@/components/flow/canvas/run-canvas';
import type { StepRun } from '@/components/flow/types';
import type { XY } from '@/lib/canvas/layout';
import { parseSteps } from '@/lib/canvas/yaml-graph';

configure({ testIdAttribute: 'data-test' });

// React Flow measures with these; jsdom has none of them
class Matrix {
    m41 = 0;
    m42 = 0;
    a = 1;
    d = 1;
    constructor(_init?: unknown) {}
}
globalThis.DOMMatrixReadOnly ??= Matrix as unknown as typeof DOMMatrixReadOnly;

const SRC = `# keep me
name: demo
steps:
  build:
    job: ribs.build
    queue: ribs
  ship:
    needs: [ build ]
    uses: release
    with: { repo: x/y }
`;

function Harness({
    start = SRC,
    readOnly = false,
    errors,
    spy,
}: {
    start?: string;
    readOnly?: boolean;
    errors?: string[];
    spy?: (y: string) => void;
}) {
    const [yaml, setYaml] = useState(start);
    const layout = useRef<Record<string, XY>>({});

    return (
        <>
            <CanvasEditor
                yaml={yaml}
                onYaml={(y) => {
                    setYaml(y);
                    spy?.(y);
                }}
                readOnly={readOnly}
                errors={errors ?? null}
                layout={layout}
                onOpenYaml={() => undefined}
            />
            <pre data-test="out">{yaml}</pre>
        </>
    );
}

const out = () => screen.getByTestId('out').textContent ?? '';

describe('the canvas editor (owner)', () => {
    it('draws a node for each step and the palette adds each kind to the YAML', async () => {
        const user = userEvent.setup();
        render(<Harness />);

        expect(screen.getByTestId('node-build')).toBeInTheDocument();
        expect(screen.getByTestId('node-ship')).toBeInTheDocument();

        await user.click(screen.getByRole('button', { name: /add step/i }));
        await user.click(await screen.findByTestId('palette-job'));
        expect(out()).toContain('job: ""');

        await user.click(screen.getByRole('button', { name: /add step/i }));
        await user.click(await screen.findByRole('radio', { name: 'deno' }));
        await user.click(screen.getByTestId('palette-script'));
        expect(out()).toContain('shell: deno');
        expect(out()).toContain('run: |');

        await user.click(screen.getByRole('button', { name: /add step/i }));
        await user.click(await screen.findByTestId('palette-wait-http'));
        expect(out()).toContain('uses: wait-http');
        expect(out()).toContain('# keep me');
        expect(parseSteps(out()).ok).toBe(true);
    });

    it('edits the selected step from the side panel and writes the YAML', async () => {
        const user = userEvent.setup();
        render(<Harness />);

        await user.click(screen.getByTestId('list-build'));
        const panel = await screen.findByTestId('inspector');
        const queue = within(panel).getByLabelText('Queue');
        await user.clear(queue);
        await user.type(queue, 'pos');
        expect(out()).toContain('queue: pos');

        await user.click(within(panel).getByLabelText(/needs approval/i));
        expect(out()).toContain('approval: true');

        // the needs boxes draw and cut edges: ship already needs build, build can't need ship
        const needs = within(panel).getByTestId('needs');
        expect(within(needs).getByRole('checkbox')).toBeDisabled();
        expect(within(needs).getByText(/would make a loop/)).toBeInTheDocument();
    });

    it('renames a step and the steps that need it follow', async () => {
        const user = userEvent.setup();
        render(<Harness />);

        await user.click(screen.getByTestId('list-build'));
        const id = await screen.findByLabelText('Id');
        await user.clear(id);
        await user.type(id, 'compile{Enter}');
        await waitFor(() => expect(out()).toContain('compile:'));
        expect(out()).toContain('needs: [ compile ]');
    });

    it('marks the node Validate named and lists its problems in the panel', async () => {
        const user = userEvent.setup();
        render(
            <Harness errors={['line 9: step `ship`: `with` key `x y` must match ^[A-Za-z_]']} />,
        );

        expect(screen.getByTestId('node-ship')).toHaveAttribute('data-invalid', 'true');
        expect(screen.getByTestId('node-build')).not.toHaveAttribute('data-invalid');

        await user.click(screen.getByTestId('list-ship'));
        const list = await screen.findByTestId('step-errors');
        expect(list).toHaveTextContent('step `ship`: `with` key `x y`');
        expect(list).not.toHaveTextContent('line 9');
    });

    it('says so when the YAML does not parse, and offers the YAML tab', () => {
        render(<Harness start={'steps:\n  a: { job: x\n'} />);

        expect(screen.getByText(/can’t read this YAML/)).toBeInTheDocument();
        expect(screen.getByRole('button', { name: /open the yaml tab/i })).toBeInTheDocument();
    });

    it('shows an empty pipeline as an empty canvas with a way to start', () => {
        render(<Harness start={'name: empty\n'} />);

        expect(screen.getByTestId('canvas-empty')).toHaveTextContent('No steps yet');
        expect(screen.getByRole('button', { name: /add step/i })).toBeInTheDocument();
    });
});

describe('the canvas for staff is read-only', () => {
    it('has no way to add, and every field of a step is read but not changed', async () => {
        const user = userEvent.setup();
        const spy = vi.fn();
        render(<Harness readOnly spy={spy} />);

        // the page's one owner-only note says it; the canvas adds no second notice
        expect(screen.queryByText(/Read-only/)).toBeNull();
        expect(screen.queryByRole('button', { name: /add step/i })).toBeNull();
        // the nodes cannot be dragged, connected or deleted
        expect(screen.getByTestId('node-build')).toBeInTheDocument();

        await user.click(screen.getByTestId('list-build'));
        const panel = await screen.findByTestId('inspector');
        expect(within(panel).getByLabelText('Id')).toBeDisabled();
        expect(within(panel).getByLabelText('Queue')).toBeDisabled();
        expect(within(panel).getByLabelText('Job')).toBeDisabled();
        expect(within(panel).getByLabelText(/needs approval/i)).toBeDisabled();
        expect(within(panel).queryByRole('button', { name: /delete/i })).toBeNull();
        expect(within(panel).queryByRole('button', { name: /^add /i })).toBeNull();

        await user.type(within(panel).getByLabelText('Queue'), 'x');
        await user.keyboard('{Delete}');
        expect(spy).not.toHaveBeenCalled();
        expect(out()).toBe(SRC);
    });

    it('has a palette that does nothing when disabled', async () => {
        const user = userEvent.setup();
        const add = vi.fn();
        render(<Palette disabled onAdd={add} />);

        for (const id of ['job', 'script', 'checkout', 'tar', 'sha256', 'release', 'http', 'wait-http', 'approval']) {
            const item = screen.getByTestId(`palette-${id}`);
            expect(item).toBeDisabled();
            expect(item).toHaveAttribute('draggable', 'false');
            await user.click(item);
        }

        expect(add).not.toHaveBeenCalled();
    });
});

describe('the palette', () => {
    it('has one item for each kind, and the script carries its shell', async () => {
        const user = userEvent.setup();
        const add = vi.fn();
        render(<Palette disabled={false} onAdd={add} />);

        await user.click(screen.getByTestId('palette-job'));
        await user.click(screen.getByRole('radio', { name: 'lua' }));
        await user.click(screen.getByTestId('palette-script'));
        await user.click(screen.getByTestId('palette-approval'));
        await user.click(screen.getByTestId('palette-http'));

        expect(add.mock.calls.map((c) => c[0])).toEqual([
            { type: 'job' },
            { type: 'script', shell: 'lua' },
            { type: 'approval' },
            { type: 'uses', name: 'http' },
        ]);
        expect(screen.getByTestId('palette-checkout')).toHaveAttribute('draggable', 'true');
    });
});

describe('the run view graph', () => {
    const run: StepRun[] = [
        { key: 'list', step: 'list', state: 'STEP_STATE_SUCCEEDED', startedAt: '1000', finishedAt: '4000' },
        { key: 'snap', step: 'snap', needs: ['list'], state: 'STEP_STATE_RUNNING', startedAt: '4000' },
        { key: 'snap[shop=a]', step: 'snap', needs: ['list'], matrix: { shop: 'a' }, state: 'STEP_STATE_SUCCEEDED', startedAt: '4000', finishedAt: '6000' },
        { key: 'snap[shop=b]', step: 'snap', needs: ['list'], matrix: { shop: 'b' }, state: 'STEP_STATE_FAILED', startedAt: '4000', finishedAt: '5000' },
        { key: 'deploy', step: 'deploy', needs: ['snap'], state: 'STEP_STATE_WAITING_APPROVAL' },
    ];

    it('draws a node per step with its state, collapses a matrix into a count and opens on click', async () => {
        const user = userEvent.setup();
        const pick = vi.fn();
        render(
            <>
                <RunCanvas steps={run} picked="list" onPick={pick} />
                <RunHistory steps={run} picked="list" onPick={pick} />
            </>,
        );

        expect(screen.getByTestId('node-list')).toHaveAttribute('data-state', 'succeeded');
        expect(screen.getByTestId('node-snap')).toHaveAttribute('data-state', 'failed');
        expect(screen.getByTestId('node-snap')).toHaveTextContent('1 of 2 done · 1 failed');
        expect(screen.getByTestId('node-deploy')).toHaveAttribute('data-state', 'waiting_approval');
        expect(screen.getByTestId('node-list')).toHaveTextContent('took 3.0 s');
        // the step history beside it (under it on a phone)
        expect(screen.getByTestId('step-list')).toBeInTheDocument();

        await user.click(screen.getByTestId('list-snap'));
        // a matrix node opens the child that needs a look: the failed one
        expect(pick).toHaveBeenCalledWith('snap[shop=b]');
    });
});

describe('the palette on a touch screen or in a sheet', () => {
    it('has no drag handles and says what a press does', async () => {
        const user = userEvent.setup();
        const add = vi.fn();
        const { container } = render(<Palette disabled={false} touch onAdd={add} />);

        expect(screen.getByTestId('palette-job')).toHaveAttribute('draggable', 'false');
        expect(container.querySelector('.lucide-grip-vertical')).toBeNull();
        const text = screen.getByTestId('palette').textContent ?? '';
        expect(text).not.toMatch(/drop it|drag/i);
        expect(text).toMatch(/add it after the selected step/i);
        expect(text).toMatch(/Approval toggles approval on the selected step/);

        await user.click(screen.getByTestId('palette-approval'));
        expect(add).toHaveBeenCalledWith({ type: 'approval' });
    });
});

describe('long lists are paged', () => {
    const many: StepRun[] = Array.from({ length: 45 }, (_, i) => ({
        key: `s${i}`,
        step: `s${i}`,
        state: 'STEP_STATE_SUCCEEDED',
        startedAt: '1000',
        finishedAt: '2000',
    }));

    it('shows 20 steps in the list, then 20 more on a press', async () => {
        const user = userEvent.setup();
        render(<RunHistory steps={many} picked="s0" onPick={() => undefined} />);

        const list = () => within(screen.getByTestId('step-list')).getAllByRole('listitem');
        expect(list()).toHaveLength(20);
        await user.click(screen.getByTestId('step-list-more'));
        expect(list()).toHaveLength(40);
        await user.click(screen.getByTestId('step-list-more'));
        expect(list()).toHaveLength(45);
        expect(screen.queryByTestId('step-list-more')).toBeNull();
    });

    it('has no minimap in the run view', () => {
        const { container } = render(
            <RunCanvas
                steps={[{ key: 'a', step: 'a', state: 'STEP_STATE_SUCCEEDED' }]}
                picked="a"
                onPick={() => undefined}
            />,
        );

        expect(container.querySelector('.react-flow__minimap')).toBeNull();
    });
});
