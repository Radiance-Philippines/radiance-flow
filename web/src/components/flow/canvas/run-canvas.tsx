import '@xyflow/react/dist/style.css';
import {
    Background,
    BackgroundVariant,
    Controls,
    type Edge,
    MarkerType,
    ReactFlow,
    useNodesInitialized,
    useNodesState,
    useReactFlow,
    useStore,
} from '@xyflow/react';
import { useEffect, useMemo } from 'react';
import { useMedia } from '@/hooks/use-media';
import { StepList } from '@/components/flow/canvas/step-list';
import {
    nodeTypes,
    type StepFlowNode,
} from '@/components/flow/canvas/step-node';
import { fDuration, stateKey } from '@/components/flow/flow-ui';
import type { StepRun } from '@/components/flow/types';
import { arrange } from '@/lib/canvas/layout';
import { countLine, runNodes } from '@/lib/canvas/run-graph';

/**
 * Fits the graph to its nodes (with padding) once they are measured, and again whenever the panel is resized (a
 * window, a rotated tablet, the page's columns), so the nodes are never tiny in a corner.
 */
function FitToNodes() {
    const rf = useReactFlow();
    const ready = useNodesInitialized();
    const width = useStore((st) => st.width);
    const height = useStore((st) => st.height);
    const count = useStore((st) => st.nodeLookup.size);

    useEffect(() => {
        if (!ready || width <= 0 || height <= 0) {
            return;
        }

        const frame = requestAnimationFrame(() =>
            void rf.fitView({ padding: 0.18, minZoom: 0.3, maxZoom: 1, duration: 0 }),
        );

        return () => cancelAnimationFrame(frame);
    }, [ready, width, height, count, rf]);

    return null;
}

const GOING = ['RUNNING', 'QUEUED', 'WAITING_APPROVAL'];

/**
 * The run as a graph: the pipeline's steps with their live state (a matrix step is one node with a count), read
 * only. The page re-reads the run while it lives (useFlowLive), so a state change repaints its node.
 */
export function RunCanvas({
    steps,
    picked,
    onPick,
}: {
    steps: StepRun[];
    picked: string | null;
    onPick: (key: string) => void;
}) {
    const calm = useMedia('(prefers-reduced-motion: reduce)');
    const groups = useMemo(() => runNodes(steps), [steps]);
    const shape = groups.map((g) => `${g.id}<${g.needs.join(',')}`).join('|');
    // positions depend on the shape of the graph only, not on states
    // eslint-disable-next-line react-hooks/exhaustive-deps
    const at = useMemo(() => arrange(groups), [shape]);
    const open = groups.find(
        (g) => g.key === picked || g.children.some((c) => c.key === picked),
    )?.id;
    const nodes = useMemo<StepFlowNode[]>(
        () =>
            groups.map((g) => ({
                id: g.id,
                type: 'step' as const,
                position: at[g.id] ?? { x: 0, y: 0 },
                selected: g.id === open,
                draggable: false,
                connectable: false,
                deletable: false,
                data: {
                    id: g.id,
                    kind: 'job' as const,
                    sub: g.children.length > 0 ? `${g.children.length} runs` : '',
                    approval: g.approval,
                    matrix: g.children.length > 0 ? 1 : 0,
                    errors: [],
                    state: g.state,
                    counts: countLine(g),
                    duration:
                        g.startedAt > 0
                            ? fDuration(
                                  (g.finishedAt > 0 ? g.finishedAt : Date.now()) -
                                      g.startedAt,
                              )
                            : '',
                    live: g.startedAt > 0 && g.finishedAt === 0,
                },
            })),
        [groups, at, open],
    );
    // React Flow measures the nodes through onNodesChange: without it they are never "initialized" and nothing fits
    const [shown, setShown, onNodesChange] = useNodesState<StepFlowNode>(nodes);

    useEffect(() => {
        setShown((prev) =>
            nodes.map((n) => ({
                ...n,
                measured: prev.find((p) => p.id === n.id)?.measured,
            })),
        );
    }, [nodes, setShown]);

    const ids = new Set(groups.map((g) => g.id));
    const edges = useMemo<Edge[]>(
        () =>
            groups.flatMap((g) =>
                g.needs
                    .filter((n) => ids.has(n))
                    .map((n) => ({
                        id: `${n}->${g.id}`,
                        source: n,
                        target: g.id,
                        type: 'smoothstep',
                        animated: !calm && GOING.includes(stateKey(g.state)),
                        markerEnd: { type: MarkerType.ArrowClosed },
                    })),
            ),
        // eslint-disable-next-line react-hooks/exhaustive-deps
        [groups, calm],
    );

    return (
        <div
            className="h-full min-h-[16rem] overflow-hidden rounded-xl border bg-muted/30"
            data-test="step-graph"
        >
            <ReactFlow<StepFlowNode, Edge>
                nodes={shown}
                onNodesChange={onNodesChange}
                edges={edges}
                nodeTypes={nodeTypes}
                nodesDraggable={false}
                nodesConnectable={false}
                edgesFocusable={false}
                deleteKeyCode={null}
                elementsSelectable
                onNodeClick={(_, n) => {
                    const g = groups.find((x) => x.id === n.id);

                    if (g) {
                        onPick(g.key);
                    }
                }}
                minZoom={0.2}
                maxZoom={1.5}
                zoomOnDoubleClick={false}
                aria-label="Run graph"
            >
                <Background variant={BackgroundVariant.Dots} gap={18} />
                <Controls showInteractive={false} />
                <FitToNodes />
            </ReactFlow>
        </div>
    );
}

/** The steps of the run as a list, newest state first in the eye: a row picks its step (the run page's right column) */
export function RunHistory({
    steps,
    picked,
    onPick,
}: {
    steps: StepRun[];
    picked: string | null;
    onPick: (key: string) => void;
}) {
    const groups = useMemo(() => runNodes(steps), [steps]);
    const open = groups.find(
        (g) => g.key === picked || g.children.some((c) => c.key === picked),
    )?.id;

    return (
        <StepList
            always
            label="Steps of this run"
            selected={open ?? null}
            onPick={(id) => {
                const g = groups.find((x) => x.id === id);

                if (g) {
                    onPick(g.key);
                }
            }}
            items={groups.map((g) => ({
                id: g.id,
                icon: 'job',
                sub: g.children.length > 0 ? `${g.children.length} runs` : '',
                needs: g.needs,
                approval: g.approval,
                state: g.state,
                extra: countLine(g),
            }))}
        />
    );
}
