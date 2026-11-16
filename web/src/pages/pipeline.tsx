import { Link } from '@/components/link';
import { router } from '@/lib/router';
import type { ColumnDef } from '@tanstack/react-table';
import {
    ArrowLeft,
    CheckCircle2,
    FileCode2,
    GitCommitHorizontal,
    History,
    ListPlus,
    Play,
    RotateCcw,
    Save,
    ShieldCheck,
    Trash2,
    Workflow,
    XCircle,
} from 'lucide-react';
import { useRef, useState } from 'react';
import { CanvasEditor } from '@/components/flow/canvas/lazy';
import type { XY } from '@/lib/canvas/layout';
import { DataTable } from '@/components/data-table';
import { PipelineWizard } from '@/components/flow/pipeline-wizard';
import { RunForm } from '@/components/flow/run-form';
import {
    Boundary,
    ConfirmDialog,
    flowJson,
    FlowShell,
    Unavailable,
    useFlowLive,
    useOwner,
} from '@/components/flow/flow-ui';
import { errorLineNumbers, YamlEditor } from '@/components/flow/yaml-editor';
import type { Answer, Paged, Pipeline, Run } from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { Pills } from '@/components/pills';
import { Callout, Field } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { RUN_COLUMNS, sourceOf } from '@/pages/pipelines';
import flow from '@/lib/routes';

type Check = { ok: boolean; errors: string[]; offline?: boolean } | null;

function Panel({
    pipeline,
    starter,
    runs,
}: {
    pipeline: Pipeline | null;
    starter: string;
    runs?: Answer<Paged<Run>> | null;
}) {
    const owner = useOwner();
    const [tab, setTab] = useState<'canvas' | 'yaml' | 'run' | 'runs'>(
        'canvas',
    );
    // the YAML has no positions: where the canvas put each step, kept while the tab is away
    const layout = useRef<Record<string, XY>>({});
    const saved = pipeline?.yaml ?? starter;
    const [yaml, setYaml] = useState(saved);
    const [check, setCheck] = useState<Check>(null);
    const [checking, setChecking] = useState(false);
    const [message, setMessage] = useState('');
    const [errors, setErrors] = useState<Record<string, string>>({});
    const [busy, setBusy] = useState(false);
    const [wizard, setWizard] = useState(false);
    const [drop, setDrop] = useState(false);
    const repo = pipeline?.source === 'PIPELINE_SOURCE_REPO';
    const dirty = yaml !== saved;

    useFlowLive(['flow.runs'], { only: ['runs'], enabled: tab === 'runs' });

    /** Ask Flow whether the YAML is good; true when it is (the answer is shown either way) */
    const validate = async (): Promise<boolean> => {
        setChecking(true);

        try {
            const r = await flowJson<{
                ok: boolean;
                errors: string[];
                offline?: boolean;
            }>(flow.pipelines.validate.url(), {
                method: 'POST',
                body: { yaml },
            });
            setCheck({
                ok: r.data.ok === true,
                errors: r.data.errors ?? [],
                offline: r.data.offline,
            });

            return r.data.ok === true;
        } catch {
            setCheck({
                ok: false,
                errors: ['The admin didn’t answer.'],
                offline: true,
            });

            return false;
        } finally {
            setChecking(false);
        }
    };

    // Validate first (its problems land on the steps they are about), then Put
    const save = async () => {
        if (await validate()) {
            put();
        }
    };

    const put = () =>
        router.put(
            flow.pipelines.save.url(),
            {
                yaml,
                source: repo ? 'repo' : 'flow',
                repo: pipeline?.repo,
                path: pipeline?.path,
                sha: pipeline?.sha,
                ref: pipeline?.ref,
                message,
            },
            {
                preserveScroll: true,
                onStart: () => setBusy(true),
                onFinish: () => setBusy(false),
                onError: (e) => setErrors(e),
                onSuccess: () => setErrors({}),
            },
        );

    const runColumns: ColumnDef<Run>[] = RUN_COLUMNS;

    return (
        <>
            <Pills
                id="flow-pipeline-tab"
                label="Pipeline"
                value={tab}
                onChange={setTab}
                items={[
                    { value: 'canvas', title: 'Canvas', icon: Workflow },
                    { value: 'yaml', title: 'YAML', icon: FileCode2 },
                    ...(pipeline
                        ? [
                              {
                                  value: 'run' as const,
                                  title: 'Run',
                                  icon: Play,
                              },
                              {
                                  value: 'runs' as const,
                                  title: 'Runs',
                                  icon: History,
                              },
                          ]
                        : []),
                ]}
            />

            {(tab === 'yaml' || tab === 'canvas') && (
                <div className="flex flex-col gap-4">
                    {repo && (
                        <Callout
                            tone="info"
                            icon={GitCommitHorizontal}
                            title={`Kept in the repo ${pipeline?.repo}`}
                        >
                            <p>
                                {pipeline?.path} on {pipeline?.ref} at{' '}
                                {(pipeline?.sha ?? '').slice(0, 7)}. Saving
                                commits this YAML back to the repo; a push there
                                runs it.
                            </p>
                        </Callout>
                    )}
                    {tab === 'yaml' ? (
                        <YamlEditor
                            value={yaml}
                            onChange={(v) => {
                                setYaml(v);
                                setCheck(null);
                            }}
                            readOnly={!owner}
                            errorLines={errorLineNumbers(check?.errors ?? [])}
                        />
                    ) : (
                        <CanvasEditor
                            yaml={yaml}
                            onYaml={(v) => {
                                setYaml(v);
                                setCheck(null);
                            }}
                            readOnly={!owner}
                            errors={
                                check && !check.ok && !check.offline
                                    ? check.errors
                                    : null
                            }
                            layout={layout}
                            onOpenYaml={() => setTab('yaml')}
                        />
                    )}

                    {check && (
                        <div data-test="validation">
                            {check.ok ? (
                                <Callout
                                    tone="ok"
                                    icon={CheckCircle2}
                                    title="The YAML is valid"
                                />
                            ) : (
                                <Callout
                                    tone={check.offline ? 'warn' : 'error'}
                                    icon={XCircle}
                                    title={`${check.errors.length} problem${check.errors.length === 1 ? '' : 's'} found`}
                                >
                                    <ul className="list-disc pl-5 font-mono text-xs">
                                        {check.errors.map((e) => (
                                            <li key={e}>{e}</li>
                                        ))}
                                    </ul>
                                </Callout>
                            )}
                        </div>
                    )}

                    {repo && owner && (
                        <Field
                            label="Commit message"
                            htmlFor="commit-message"
                            hint="Saving commits to the repo with this message."
                            error={errors.message}
                        >
                            <Input
                                id="commit-message"
                                value={message}
                                onChange={(e) => setMessage(e.target.value)}
                                placeholder="Update site-snapshot pipeline"
                            />
                        </Field>
                    )}

                    <div className="flex flex-col gap-2 md:flex-row md:flex-wrap md:items-center">
                        {/* on a phone Validate and Save stay in a bar at the bottom of the screen */}
                        <div
                            className="fixed inset-x-0 bottom-0 z-20 grid grid-cols-2 gap-2 border-t bg-background/95 px-4 py-2 backdrop-blur md:static md:order-1 md:flex md:border-0 md:bg-transparent md:p-0 md:backdrop-blur-none"
                            data-test="primary-actions"
                        >
                        <Button
                            variant="outline"
                            onClick={() => void validate()}
                            disabled={checking}
                        >
                            <ShieldCheck className="size-4" />{' '}
                            {checking ? 'Checking…' : 'Validate'}
                        </Button>
                        <Button
                            onClick={() => void save()}
                            disabled={!owner || busy || checking || !dirty}
                            title={owner ? undefined : OWNER_ONLY_REASON}
                        >
                            {repo ? (
                                <GitCommitHorizontal className="size-4" />
                            ) : (
                                <Save className="size-4" />
                            )}
                            {busy
                                ? 'Saving…'
                                : repo
                                  ? 'Commit and save'
                                  : 'Save'}
                        </Button>
                        </div>
                        <div className="order-3 h-12 md:hidden" aria-hidden />
                        <div className="order-1 grid grid-cols-2 gap-2 md:order-2 md:flex md:flex-1 md:flex-wrap">
                        <Button
                            variant="outline"
                            className="col-span-2 md:col-auto"
                            onClick={() => setWizard(true)}
                            disabled={!owner}
                            title={owner ? undefined : OWNER_ONLY_REASON}
                        >
                            <ListPlus className="size-4" /> Step-by-step editor
                        </Button>
                        <Button
                            variant="ghost"
                            onClick={() => {
                                setYaml(saved);
                                setCheck(null);
                            }}
                            disabled={!dirty}
                        >
                            <RotateCcw className="size-4" /> Undo changes
                        </Button>
                        {pipeline && (
                            <Button
                                variant="ghost"
                                className="text-red-600 md:ml-auto"
                                disabled={!owner}
                                title={owner ? undefined : OWNER_ONLY_REASON}
                                onClick={() => setDrop(true)}
                            >
                                <Trash2 className="size-4" /> Delete
                            </Button>
                        )}
                        </div>
                    </div>
                    <PipelineWizard
                        open={wizard}
                        onOpenChange={setWizard}
                        onYaml={(y) => {
                            setYaml(y);
                            setCheck(null);
                        }}
                    />
                    <ConfirmDialog
                        open={drop}
                        onOpenChange={setDrop}
                        title={`Delete ${pipeline?.name}?`}
                        confirm="Delete the pipeline"
                        icon={<Trash2 className="size-4" />}
                        onConfirm={() =>
                            router.delete(
                                flow.pipelines.destroy.url({
                                    name: pipeline?.name ?? '',
                                }),
                            )
                        }
                    >
                        Its runs stay in Flow’s history.{' '}
                        {repo
                            ? 'The file in the repo is not touched.'
                            : 'This can’t be undone.'}
                    </ConfirmDialog>
                </div>
            )}

            {tab === 'run' && pipeline && (
                <RunForm
                    params={pipeline.params ?? []}
                    owner={owner}
                    busy={busy}
                    onRun={(params) =>
                        router.post(
                            flow.pipelines.start.url({ name: pipeline.name }),
                            { params, requestId: crypto.randomUUID() },
                            {
                                onStart: () => setBusy(true),
                                onFinish: () => setBusy(false),
                            },
                        )
                    }
                />
            )}

            {tab === 'runs' &&
                (isError(runs) ? (
                    <Unavailable answer={runs} />
                ) : (
                    <DataTable
                        page={runs ?? undefined}
                        only={['runs']}
                        columns={runColumns}
                        getRowId={(r) => r.id}
                        search={false}
                        noun={['run', 'runs']}
                        onRowClick={(r) =>
                            router.visit(
                                flow.pipelines.runs.show.url({ id: r.id }),
                            )
                        }
                        empty={
                            <p className="px-4 py-10 text-center text-sm text-muted-foreground">
                                No runs yet. Open the Run tab to start one.
                            </p>
                        }
                    />
                ))}
        </>
    );
}

export default function FlowPipeline({
    name,
    starter,
    pipeline,
    runs,
}: {
    name: string | null;
    starter: string;
    pipeline?: Answer<Pipeline> | null;
    runs?: Answer<Paged<Run>> | null;
}) {
    return (
        <FlowShell
            title={name ?? 'New pipeline'}
            description={
                name
                    ? 'Read the canvas or the YAML, validate it, run it, and see its runs.'
                    : 'Draw the steps on the canvas, or write the YAML. Validate before you save.'
            }
            actions={
                <Button variant="outline" asChild>
                    <Link href={flow.pipelines.index()}>
                        <ArrowLeft className="size-4" /> All pipelines
                    </Link>
                </Button>
            }
            ownerWhat="edit, save, run or delete pipelines"
        >
            {name === null ? (
                <Panel pipeline={null} starter={starter} />
            ) : (
                <Boundary data={pipeline ?? undefined}>
                    {(p) => (
                        <>
                            <p className="-mt-3 text-sm text-muted-foreground">
                                Kept in: {sourceOf(p)}
                            </p>
                            <Panel pipeline={p} starter={starter} runs={runs} />
                        </>
                    )}
                </Boundary>
            )}
        </FlowShell>
    );
}
