import '@xyflow/react/dist/style.css';
import {
    Background,
    BackgroundVariant,
    type Connection,
    Controls,
    type Edge,
    MarkerType,
    MiniMap,
    type NodeChange,
    ReactFlow,
    ReactFlowProvider,
    useEdgesState,
    useNodesInitialized,
    useNodesState,
    useReactFlow,
    useStore,
} from '@xyflow/react';
import {
    FileCode2,
    LayoutDashboard,
    MousePointerClick,
    Plus,
    TriangleAlert,
    Workflow,
} from 'lucide-react';
import {
    type MutableRefObject,
    useCallback,
    useEffect,
    useMemo,
    useRef,
    useState,
} from 'react';
import { toast } from 'sonner';
import { Inspector } from '@/components/flow/canvas/inspector';
import {
    DRAG_TYPE,
    type Dropped,
    Palette,
} from '@/components/flow/canvas/palette';
import {
    nodeTypes,
    type StepFlowNode,
    type StepNodeData,
} from '@/components/flow/canvas/step-node';
import { StepList } from '@/components/flow/canvas/step-list';
import { Callout } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetHeader,
    SheetTitle,
    SheetTrigger,
} from '@/components/ui/sheet';
import { useMedia } from '@/hooks/use-media';
import { fitReadable } from '@/lib/canvas/fit';
import { arrange, NODE_H, NODE_W, type XY } from '@/lib/canvas/layout';
import { useRunnerJobs } from '@/lib/runner-jobs';
import { mapErrors } from '@/lib/canvas/validation';
import {
    addEdge,
    addStep,
    CanvasYamlError,
    type Patch,
    parseSteps,
    removeEdge,
    removeStep,
    renameStep,
    type StepFields,
    updateStep,
    wouldCycle,
} from '@/lib/canvas/yaml-graph';

const NONE: StepFields[] = [];
const NO_ERRORS: Record<string, string[]> = {};

/** What a step runs, in one short line */
export function stepSub(s: StepFields): string {
    return s.kind === 'job'
        ? s.job
        : s.kind === 'uses'
          ? s.uses
          : `${s.shell || 'bash'} script`;
}

export const stepIcon = (s: StepFields): string =>
    s.kind === 'uses' ? s.uses : s.kind === 'script' ? 'script' : 'job';

const toData = (s: StepFields, errors: string[]): StepNodeData => ({
    id: s.id,
    kind: s.kind,
    sub: s.kind === 'script' ? `${s.shell || 'bash'}` : stepSub(s),
    approval: s.approval,
    matrix: s.matrix.length,
    errors,
});

export type CanvasEditorProps = {
    yaml: string;
    onYaml: (yaml: string) => void;
    /** staff: the canvas can be read, panned and zoomed, nothing more */
    readOnly: boolean;
    /** what Validate said ("line 12: step `a` …"), put on the steps it is about */
    errors: string[] | null;
    /** where each step sits; the YAML has no positions, so the page keeps them across tabs */
    layout: MutableRefObject<Record<string, XY>>;
    onOpenYaml: () => void;
};

function Editor({
    yaml,
    onYaml,
    readOnly,
    errors,
    layout,
    onOpenYaml,
}: CanvasEditorProps) {
    const parsed = useMemo(() => parseSteps(yaml), [yaml]);
    const steps = parsed.ok ? parsed.steps : NONE;
    const byStep = useMemo(
        () => (errors ? mapErrors(yaml, errors).byStep : NO_ERRORS),
        [errors, yaml],
    );
    const rf = useReactFlow<StepFlowNode, Edge>();
    const [nodes, setNodes, onNodesChange] = useNodesState<StepFlowNode>([]);
    const [edges, setEdges, onEdgesChange] = useEdgesState<Edge>([]);
    const [selected, setSelected] = useState<string | null>(null);
    const [sheet, setSheet] = useState(false);
    const pending = useRef<string | null>(null);
    const fitted = useRef(false);
    const inspectorRef = useRef<HTMLDivElement>(null);
    const wide = useMedia('(min-width: 1280px)');
    const narrow = useMedia('(max-width: 767px)');
    const coarse = useMedia('(pointer: coarse)');
    // a sheet, a phone or a finger: items are pressed, not dragged
    const touch = !wide || coarse;
    const width = useStore((st) => st.width);
    const height = useStore((st) => st.height);
    const ready = useNodesInitialized();
    const step = steps.find((s) => s.id === selected) ?? null;
    // the job names the runners take: the Job field and the palette's Jobs group (an editor that can't edit asks nothing)
    const jobs = useRunnerJobs(!readOnly);

    // the YAML is the truth: the nodes and edges are read from it again after every edit
    useEffect(() => {
        const missing = steps.filter((s) => !layout.current[s.id]);

        if (missing.length > 0) {
            const auto = arrange(steps);
            // the steps that already sit somewhere keep their place; the new ones go where dagre puts them
            // relative to those (dagre's frame is not the page's)
            const known = steps.filter((s) => layout.current[s.id]);
            const dx = known.length
                ? known.reduce((a, s) => a + layout.current[s.id].x - auto[s.id].x, 0) / known.length
                : 0;
            const dy = known.length
                ? known.reduce((a, s) => a + layout.current[s.id].y - auto[s.id].y, 0) / known.length
                : 0;

            for (const m of missing) {
                layout.current[m.id] = { x: auto[m.id].x + dx, y: auto[m.id].y + dy };
            }
        }

        const pick = pending.current;
        pending.current = null;

        setNodes((prev) =>
            steps.map((s) => {
                const old = prev.find((n) => n.id === s.id);

                return {
                    ...old,
                    id: s.id,
                    type: 'step' as const,
                    position: old?.position ?? layout.current[s.id],
                    data: toData(s, byStep[s.id] ?? []),
                    selected: pick !== null ? s.id === pick : old?.selected,
                    draggable: !readOnly,
                    deletable: !readOnly,
                    connectable: !readOnly,
                };
            }),
        );

        if (pick !== null) {
            setSelected(pick);
        }

        const ids = new Set(steps.map((s) => s.id));

        setEdges((prev) =>
            steps.flatMap((s) =>
                s.needs
                    .filter((n) => ids.has(n))
                    .map((n) => {
                        const id = `${n}->${s.id}`;

                        return {
                            id,
                            source: n,
                            target: s.id,
                            type: 'smoothstep',
                            markerEnd: { type: MarkerType.ArrowClosed },
                            selected: prev.find((e) => e.id === id)?.selected,
                            deletable: !readOnly,
                            className:
                                (byStep[s.id]?.length ?? 0) > 0
                                    ? 'flow-edge-bad'
                                    : undefined,
                        } satisfies Edge;
                    }),
            ),
        );
    }, [steps, byStep, readOnly, layout, setNodes, setEdges]);

    // never smaller than 75%: a bigger graph is panned, not shrunk (the text stays readable)
    const fit = useCallback(
        (animate = true) =>
            fitReadable(rf, { width, height }, { duration: animate ? 250 : 0 }),
        [rf, width, height],
    );

    useEffect(() => {
        if (ready && !fitted.current && nodes.length > 0 && width > 0 && height > 0) {
            fitted.current = true;
            fit(false);
        }
    }, [ready, nodes.length, width, height, fit]);

    useEffect(() => {
        if (!wide && selected && inspectorRef.current) {
            inspectorRef.current.scrollIntoView({
                block: 'nearest',
                behavior: 'smooth',
            });
        }
    }, [selected, wide]);

    /** Write an edit to the YAML; a refusal (a loop, a taken id, bad YAML) is said in a toast */
    const apply = useCallback(
        (change: (y: string) => string): boolean => {
            if (readOnly) {
                return false;
            }

            try {
                onYaml(change(yaml));

                return true;
            } catch (e) {
                toast.error(
                    e instanceof CanvasYamlError
                        ? e.message
                        : 'The YAML could not be changed.',
                );

                return false;
            }
        },
        [yaml, onYaml, readOnly],
    );

    const place = (id: string, at: XY) => {
        layout.current[id] = at;
    };

    const add = (what: Dropped, at?: XY) => {
        if (what.type === 'approval') {
            if (!selected) {
                toast.info('Select a step first, then press Approval.');

                return;
            }

            // pressed on a step that already has it: it is taken off again
            const on = !step?.approval;

            if (apply((y) => updateStep(y, selected, { approval: on }))) {
                toast.success(
                    on
                        ? `${selected} now needs approval.`
                        : `${selected} no longer needs approval.`,
                );
            }

            return;
        }

        const after = at ? null : selected;
        let created = '';
        const done = apply((y) => {
            const r = addStep(y, what, after ? [after] : []);
            created = r.id;

            return r.yaml;
        });

        if (!done) {
            return;
        }

        if (at) {
            place(created, at);
        } else if (after) {
            const from = layout.current[after] ?? { x: 0, y: 0 };
            const siblings = steps.filter((s) => s.needs.includes(after)).length;
            place(created, {
                x: from.x + NODE_W + 70,
                y: from.y + siblings * (NODE_H + 24),
            });
        } else {
            const box = document
                .querySelector('[data-test=canvas]')
                ?.getBoundingClientRect();
            const centre = box
                ? rf.screenToFlowPosition({
                      x: box.left + box.width / 2,
                      y: box.top + box.height / 2,
                  })
                : { x: 0, y: 0 };
            place(created, {
                x: centre.x - NODE_W / 2 + (steps.length % 4) * 24,
                y: centre.y - NODE_H / 2 + (steps.length % 4) * 24,
            });
        }

        pending.current = created;
    };

    const onDrop = (e: React.DragEvent) => {
        const raw = e.dataTransfer.getData(DRAG_TYPE);

        if (!raw || readOnly) {
            return;
        }

        e.preventDefault();

        const what = JSON.parse(raw) as Dropped;
        const pos = rf.screenToFlowPosition({ x: e.clientX, y: e.clientY });

        if (what.type === 'approval') {
            const hit = rf.getIntersectingNodes(
                { x: pos.x, y: pos.y, width: 1, height: 1 },
                true,
            )[0];

            if (!hit) {
                toast.info('Drop Approval onto a step.');

                return;
            }

            if (apply((y) => updateStep(y, hit.id, { approval: true }))) {
                toast.success(`${hit.id} now needs approval.`);
            }

            return;
        }

        add(what, { x: pos.x - NODE_W / 2, y: pos.y - NODE_H / 2 });
    };

    const onChanges = useCallback(
        (changes: NodeChange<StepFlowNode>[]) => {
            onNodesChange(changes);

            for (const c of changes) {
                if (c.type === 'position' && c.position) {
                    layout.current[c.id] = c.position;
                }
            }
        },
        [onNodesChange, layout],
    );

    const onConnect = (c: Connection) => {
        if (!c.source || !c.target) {
            return;
        }

        if (wouldCycle(steps, c.source, c.target)) {
            toast.error('That would make a loop: steps can’t wait on each other.');

            return;
        }

        apply((y) => addEdge(y, c.source, c.target));
    };

    const onDelete = ({
        nodes: gone,
        edges: cut,
    }: {
        nodes: { id: string }[];
        edges: { source: string; target: string }[];
    }) => {
        apply((y) => {
            let out = y;

            for (const n of gone) {
                out = removeStep(out, n.id);
            }

            const dead = new Set(gone.map((n) => n.id));

            for (const e of cut) {
                if (!dead.has(e.source) && !dead.has(e.target)) {
                    out = removeEdge(out, e.source, e.target);
                }
            }

            return out;
        });
        setSelected(null);
    };

    const arrangeAll = () => {
        const at = arrange(steps);
        layout.current = { ...at };
        setNodes((ns) =>
            ns.map((n) => ({ ...n, position: at[n.id] ?? n.position })),
        );
        window.setTimeout(() => void fit(), 50);
    };

    const onSelectionChange = useCallback(
        ({ nodes: picked }: { nodes: { id: string }[] }) =>
            setSelected(picked.length === 1 ? picked[0].id : null),
        [],
    );

    const pick = (id: string) => {
        setNodes((ns) => ns.map((n) => ({ ...n, selected: n.id === id })));
        setSelected(id);
    };

    const rename = (next: string): string | null => {
        if (!step) {
            return null;
        }

        const from = step.id;
        const ok = apply((y) => renameStep(y, from, next));

        if (ok) {
            if (layout.current[from]) {
                layout.current[next] = layout.current[from];
                delete layout.current[from];
            }

            pending.current = next;

            return null;
        }

        return 'That id can’t be used.';
    };

    const inspector = step ? (
        <div ref={inspectorRef}>
            <Inspector
                key={step.id}
                step={step}
                steps={steps}
                readOnly={readOnly}
                errors={byStep[step.id] ?? []}
                onPatch={(p: Patch) => apply((y) => updateStep(y, step.id, p))}
                onRename={rename}
                onNeeds={(other, on) =>
                    apply((y) =>
                        on ? addEdge(y, other, step.id) : removeEdge(y, other, step.id),
                    )
                }
                onDelete={() => onDelete({ nodes: [{ id: step.id }], edges: [] })}
                jobs={jobs}
            />
        </div>
    ) : null;

    const palette = (
        <Palette
            disabled={readOnly}
            touch={touch}
            jobs={jobs}
            onAdd={(w) => {
                add(w);
                setSheet(false);
            }}
        />
    );
    // the sheet's own palette is never dragged: the sheet covers the canvas
    const sheetPalette = (
        <Palette
            disabled={readOnly}
            touch
            jobs={jobs}
            onAdd={(w) => {
                add(w);
                setSheet(false);
            }}
        />
    );

    if (!parsed.ok) {
        return (
            <Callout
                tone="error"
                icon={TriangleAlert}
                title="The canvas can’t read this YAML"
            >
                <p className="font-mono text-xs">{parsed.error}</p>
                <p>Fix it in the YAML tab; the canvas comes back when it parses.</p>
                <Button
                    size="sm"
                    variant="outline"
                    className="mt-1 w-fit"
                    onClick={onOpenYaml}
                >
                    <FileCode2 className="size-4" /> Open the YAML tab
                </Button>
            </Callout>
        );
    }

    return (
        <div className="flex flex-col gap-3" data-test="canvas-editor">
            <div className="flex flex-wrap items-center gap-2">
                {!readOnly && !wide && (
                    <Sheet open={sheet} onOpenChange={setSheet}>
                        <SheetTrigger asChild>
                            <Button variant="outline" data-test="add-step">
                                <Plus className="size-4" /> Add step
                            </Button>
                        </SheetTrigger>
                        <SheetContent
                            side={narrow ? 'bottom' : 'left'}
                            className={
                                narrow
                                    ? 'scroll-thin max-h-[85vh] overflow-y-auto rounded-t-2xl'
                                    : 'scroll-thin w-72 overflow-y-auto'
                            }
                            data-test="add-sheet"
                        >
                            <SheetHeader className={narrow ? 'text-center' : undefined}>
                                <SheetTitle>Add a step</SheetTitle>
                                <SheetDescription>
                                    Press one: it joins the selected step, or
                                    lands in the middle.
                                </SheetDescription>
                            </SheetHeader>
                            <div className="px-4 pb-6">{sheetPalette}</div>
                        </SheetContent>
                    </Sheet>
                )}
                <Button
                    variant="outline"
                    onClick={arrangeAll}
                    disabled={steps.length < 2}
                    data-test="arrange"
                >
                    <LayoutDashboard className="size-4" /> Arrange
                </Button>
                <span className="ml-auto text-xs text-muted-foreground">
                    {steps.length} step{steps.length === 1 ? '' : 's'}
                </span>
            </div>

            <div
                className={
                    wide
                        ? readOnly
                            ? 'grid grid-cols-[1fr_21rem] items-start gap-3'
                            : 'grid grid-cols-[11.5rem_1fr_21rem] items-start gap-3'
                        : 'flex flex-col gap-3'
                }
            >
                {wide && !readOnly && <aside aria-label="Palette">{palette}</aside>}

                <div
                    className="relative h-[24rem] overflow-hidden rounded-xl border bg-muted/30 sm:h-[34rem] xl:h-[40rem]"
                    data-test="canvas"
                >
                    <ReactFlow<StepFlowNode, Edge>
                        nodes={nodes}
                        edges={edges}
                        nodeTypes={nodeTypes}
                        onNodesChange={onChanges}
                        onEdgesChange={onEdgesChange}
                        onConnect={onConnect}
                        onDelete={onDelete}
                        onSelectionChange={onSelectionChange}
                        isValidConnection={(c) =>
                            c.source !== c.target &&
                            !wouldCycle(steps, c.source, c.target)
                        }
                        onDrop={onDrop}
                        onDragOver={(e) => {
                            if (!readOnly) {
                                e.preventDefault();
                                e.dataTransfer.dropEffect = 'copy';
                            }
                        }}
                        nodesDraggable={!readOnly}
                        nodesConnectable={!readOnly}
                        deleteKeyCode={readOnly ? null : 'Delete'}
                        minZoom={0.2}
                        maxZoom={1.5}
                        zoomOnDoubleClick={false}
                        aria-label="Pipeline canvas"
                    >
                        <Background variant={BackgroundVariant.Dots} gap={18} />
                        <Controls showInteractive={false} />
                        {wide && (
                            <MiniMap
                                pannable
                                zoomable
                                style={{ width: 120, height: 80 }}
                                nodeBorderRadius={6}
                                nodeStrokeWidth={0}
                                nodeColor={(n) =>
                                    n.selected ? '#f6b17a' : '#a1a1aa'
                                }
                                maskColor="color-mix(in oklab, var(--background) 65%, transparent)"
                                className="!opacity-80"
                            />
                        )}
                    </ReactFlow>
                    {steps.length === 0 && (
                        <div
                            className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 p-6 text-center"
                            data-test="canvas-empty"
                        >
                            <Workflow className="size-8 text-muted-foreground" />
                            <p className="font-medium">No steps yet</p>
                            <p className="max-w-xs text-sm text-muted-foreground">
                                {readOnly
                                    ? 'This pipeline has no steps.'
                                    : touch
                                      ? 'Press Add step to start.'
                                      : 'Drag a step from the palette onto the canvas to start.'}
                            </p>
                        </div>
                    )}
                </div>

                {wide &&
                    (inspector ?? (
                        <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed p-6 text-center text-sm text-muted-foreground">
                            <MousePointerClick className="size-5" />
                            Select a step to {readOnly ? 'read' : 'edit'} it.
                        </div>
                    ))}
            </div>

            <StepList
                items={steps.map((s) => ({
                    id: s.id,
                    icon: stepIcon(s),
                    sub: stepSub(s) || 'no job yet',
                    needs: s.needs,
                    approval: s.approval,
                    errors: byStep[s.id]?.length ?? 0,
                }))}
                selected={selected}
                onPick={pick}
            />

            {!wide && inspector}

        </div>
    );
}

export function CanvasEditor(props: CanvasEditorProps) {
    return (
        <ReactFlowProvider>
            <Editor {...props} />
        </ReactFlowProvider>
    );
}
