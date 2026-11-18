import { Plus, Trash2, X } from 'lucide-react';
import { useState } from 'react';
import { JobPicker } from '@/components/flow/canvas/job-picker';
import { ICONS } from '@/components/flow/canvas/step-node';
import type { RunnerJobs } from '@/lib/runner-jobs';
import { Field } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { withoutLine } from '@/lib/canvas/validation';
import {
    COMMON_STEPS,
    type Entry,
    type Patch,
    SHELLS,
    type StepFields,
    STEP_ID,
    WHENS,
    wouldCycle,
} from '@/lib/canvas/yaml-graph';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';

/** Rows of key and value (with, env, matrix). The rows are kept here so an empty row can stay while it is typed. */
function Rows({
    label,
    hint,
    rows,
    onChange,
    disabled,
    keyPlaceholder,
    valuePlaceholder,
    mono,
}: {
    label: string;
    hint?: string;
    rows: Entry[];
    onChange: (rows: Entry[]) => void;
    disabled: boolean;
    keyPlaceholder: string;
    valuePlaceholder: string;
    mono?: boolean;
}) {
    const [draft, setDraft] = useState<Entry[]>(rows);
    const set = (next: Entry[]) => {
        setDraft(next);
        onChange(next);
    };

    return (
        <fieldset
            className="flex flex-col gap-1.5"
            data-test={`rows-${label.toLowerCase()}`}
        >
            <legend className="text-sm font-medium">{label}</legend>
            {draft.map((r, i) => (
                <div key={i} className="flex items-center gap-1.5">
                    <Input
                        aria-label={`${label} key ${i + 1}`}
                        value={r.key}
                        disabled={disabled}
                        placeholder={keyPlaceholder}
                        className="h-8 w-2/5 font-mono text-xs"
                        onChange={(e) =>
                            set(
                                draft.map((x, j) =>
                                    j === i ? { ...x, key: e.target.value } : x,
                                ),
                            )
                        }
                    />
                    <Input
                        aria-label={`${label} value ${i + 1}`}
                        value={r.value}
                        disabled={disabled}
                        placeholder={valuePlaceholder}
                        className={`h-8 flex-1 text-xs ${mono ? 'font-mono' : ''}`}
                        onChange={(e) =>
                            set(
                                draft.map((x, j) =>
                                    j === i
                                        ? { ...x, value: e.target.value }
                                        : x,
                                ),
                            )
                        }
                    />
                    {!disabled && (
                        <Button
                            type="button"
                            size="icon"
                            variant="ghost"
                            className="size-8 shrink-0"
                            aria-label={`Remove ${label} row ${i + 1}`}
                            onClick={() =>
                                set(draft.filter((_, j) => j !== i))
                            }
                        >
                            <X className="size-4" />
                        </Button>
                    )}
                </div>
            ))}
            {draft.length === 0 && disabled && (
                <p className="text-xs text-muted-foreground">None.</p>
            )}
            {!disabled && (
                <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="w-fit"
                    onClick={() => setDraft([...draft, { key: '', value: '' }])}
                >
                    <Plus className="size-4" /> Add {label.toLowerCase()}
                </Button>
            )}
            {hint && (
                <span className="text-xs text-muted-foreground">{hint}</span>
            )}
        </fieldset>
    );
}

/**
 * The side panel for the selected step: every field the YAML knows. Each change is written to the YAML at once (the
 * id on Enter or leaving the field). `readOnly` (staff) shows the same fields, disabled.
 */
export function Inspector({
    step,
    steps,
    readOnly,
    errors,
    onPatch,
    onRename,
    onNeeds,
    onDelete,
    jobs = { status: 'ready', jobs: [], retry: () => undefined },
}: {
    /** the job names the runners take (the Job field offers them) */
    jobs?: RunnerJobs & { retry: () => void };
    step: StepFields;
    steps: StepFields[];
    readOnly: boolean;
    errors: string[];
    onPatch: (patch: Patch) => void;
    onRename: (next: string) => string | null;
    onNeeds: (other: string, on: boolean) => void;
    onDelete: () => void;
}) {
    const [id, setId] = useState(step.id);
    const [idError, setIdError] = useState<string | undefined>();
    const Icon =
        step.kind === 'uses'
            ? (ICONS[step.uses] ?? ICONS.job)
            : ICONS[step.kind === 'script' ? 'script' : 'job'];
    const script = step.kind === 'script';
    const uses = step.kind === 'uses';
    const others = steps.filter((s) => s.id !== step.id);
    const off = readOnly;

    const commitId = () => {
        if (id === step.id) {
            return;
        }

        if (!STEP_ID.test(id)) {
            setIdError('Lower-case letters, digits, - and _ (up to 64).');

            return;
        }

        const problem = onRename(id);
        setIdError(problem ?? undefined);

        if (problem) {
            setId(step.id);
        }
    };

    return (
        <section
            className="flex flex-col gap-4 rounded-xl border bg-card p-4"
            data-test="inspector"
            aria-label={`Step ${step.id}`}
        >
            <div className="flex items-center gap-2">
                <Icon className="size-4 text-muted-foreground" />
                <h3 className="truncate text-base font-medium">{step.id}</h3>
                <span className="rounded-full bg-muted px-2 py-0.5 text-xs text-muted-foreground">
                    {step.kind === 'uses'
                        ? 'common step'
                        : step.kind === 'script'
                          ? 'script'
                          : 'job'}
                </span>
                {!off && (
                    <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="ml-auto text-red-600"
                        onClick={onDelete}
                    >
                        <Trash2 className="size-4" /> Delete
                    </Button>
                )}
            </div>

            {off && (
                <p className="text-xs text-muted-foreground">
                    {OWNER_ONLY_REASON} You can read every field.
                </p>
            )}

            {errors.length > 0 && (
                <ul
                    className="list-disc rounded-lg border border-red-600/40 bg-red-600/10 py-2 pr-3 pl-7 font-mono text-xs text-red-800 dark:text-red-300"
                    data-test="step-errors"
                >
                    {errors.map((e) => (
                        <li key={e}>{withoutLine(e)}</li>
                    ))}
                </ul>
            )}

            <Field label="Id" htmlFor="step-id" error={idError}>
                <Input
                    id="step-id"
                    value={id}
                    disabled={off}
                    onChange={(e) => {
                        setId(e.target.value);
                        setIdError(undefined);
                    }}
                    onBlur={commitId}
                    onKeyDown={(e) => {
                        if (e.key === 'Enter') {
                            commitId();
                        }
                    }}
                    className="font-mono text-sm"
                />
            </Field>

            {step.kind === 'job' && (
                <Field label="Job" htmlFor="step-job">
                    <JobPicker
                        id="step-job"
                        value={step.job}
                        disabled={off}
                        source={jobs}
                        onType={(job) => onPatch({ job })}
                        onPick={(j) =>
                            onPatch({
                                job: j.name,
                                // queue and runs on are filled from the runner only when they are empty
                                ...(step.queue.trim() === '' && j.queues[0]
                                    ? { queue: j.queues[0] }
                                    : {}),
                                ...(step.runsOn.every((r) => r.trim() === '') &&
                                j.labels.length > 0
                                    ? { runsOn: j.labels }
                                    : {}),
                            })
                        }
                    />
                </Field>
            )}

            {uses && (
                <Field label="Common step" htmlFor="step-uses">
                    <Select
                        value={step.uses}
                        disabled={off}
                        onValueChange={(v) => onPatch({ uses: v })}
                    >
                        <SelectTrigger id="step-uses" className="w-full">
                            <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                            {[
                                ...new Set([
                                    ...COMMON_STEPS,
                                    ...(step.uses ? [step.uses] : []),
                                ]),
                            ].map((n) => (
                                <SelectItem key={n} value={n}>
                                    {n}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                </Field>
            )}

            {script && (
                <>
                    <Field label="Shell" htmlFor="step-shell">
                        <Select
                            value={step.shell || 'bash'}
                            disabled={off}
                            onValueChange={(v) =>
                                onPatch({ shell: v === 'bash' ? '' : v })
                            }
                        >
                            <SelectTrigger id="step-shell" className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {SHELLS.map((s) => (
                                    <SelectItem key={s} value={s}>
                                        {s}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </Field>
                    <Field
                        label="Script"
                        htmlFor="step-run"
                        hint="Literal text: no ${{ }} here. Pass values in through Env."
                    >
                        <Textarea
                            id="step-run"
                            value={step.run}
                            disabled={off}
                            spellCheck={false}
                            autoCapitalize="off"
                            autoCorrect="off"
                            wrap="off"
                            rows={9}
                            onChange={(e) => onPatch({ run: e.target.value })}
                            className="field-sizing-fixed min-h-0 resize-y overflow-auto font-mono text-xs leading-5 whitespace-pre md:text-xs"
                        />
                    </Field>
                </>
            )}

            <div className="grid grid-cols-2 gap-3">
                <Field label="Queue" htmlFor="step-queue">
                    <Input
                        id="step-queue"
                        value={step.queue}
                        disabled={off}
                        onChange={(e) => onPatch({ queue: e.target.value })}
                        placeholder="e.g. ribs"
                    />
                </Field>
                <Field label="Runs on" htmlFor="step-runs-on">
                    <Input
                        id="step-runs-on"
                        value={step.runsOn.join(', ')}
                        disabled={off}
                        onChange={(e) =>
                            onPatch({ runsOn: e.target.value.split(',') })
                        }
                        placeholder="e.g. ribs02"
                    />
                </Field>
            </div>

            {!script && (
                <Rows
                    key={`with-${step.id}`}
                    label="With"
                    rows={step.with}
                    disabled={off}
                    onChange={(rows) => onPatch({ with: rows })}
                    keyPlaceholder="key"
                    valuePlaceholder="value or ${{ … }}"
                    hint={
                        uses
                            ? 'Inputs of the step; they reach it as FLOW_WITH_<KEY>.'
                            : undefined
                    }
                />
            )}
            {(script || uses) && (
                <>
                    <Rows
                        key={`env-${step.id}`}
                        label="Env"
                        rows={step.env}
                        disabled={off}
                        onChange={(rows) => onPatch({ env: rows })}
                        keyPlaceholder="NAME"
                        valuePlaceholder="value or ${{ secrets.x }}"
                        mono
                        hint="The only way a value reaches a script. Not FLOW_*."
                    />
                    <div className="flex items-center justify-between gap-3">
                        <label htmlFor="step-network" className="text-sm font-medium">
                            Network
                            <span className="block text-xs font-normal text-muted-foreground">
                                The sandbox has none unless this is on.
                            </span>
                        </label>
                        <Switch
                            id="step-network"
                            checked={step.network}
                            disabled={off}
                            onCheckedChange={(v) => onPatch({ network: v })}
                        />
                    </div>
                </>
            )}

            <div className="grid grid-cols-2 gap-3">
                <Field label="Timeout (s)" htmlFor="step-timeout">
                    <Input
                        id="step-timeout"
                        inputMode="numeric"
                        value={step.timeout}
                        disabled={off}
                        onChange={(e) => onPatch({ timeout: e.target.value })}
                        placeholder="default"
                    />
                </Field>
                <Field label="Retries" htmlFor="step-retries">
                    <Input
                        id="step-retries"
                        inputMode="numeric"
                        value={step.retries}
                        disabled={off}
                        onChange={(e) => onPatch({ retries: e.target.value })}
                        placeholder="default"
                    />
                </Field>
            </div>

            <Field label="Run when" htmlFor="step-when">
                <Select
                    value={step.when || 'success'}
                    disabled={off}
                    onValueChange={(v) => onPatch({ when: v })}
                >
                    <SelectTrigger id="step-when" className="w-full">
                        <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                        {WHENS.map((w) => (
                            <SelectItem key={w} value={w}>
                                {w === 'success'
                                    ? 'success (the steps it needs worked)'
                                    : w === 'failure'
                                      ? 'failure'
                                      : 'always'}
                            </SelectItem>
                        ))}
                    </SelectContent>
                </Select>
            </Field>

            <div className="flex items-center justify-between gap-3">
                <label htmlFor="step-coe" className="text-sm font-medium">
                    Continue on error
                    <span className="block text-xs font-normal text-muted-foreground">
                        The run goes on if this step fails.
                    </span>
                </label>
                <Switch
                    id="step-coe"
                    checked={step.continueOnError}
                    disabled={off}
                    onCheckedChange={(v) => onPatch({ continueOnError: v })}
                />
            </div>
            <div className="flex items-center justify-between gap-3">
                <label htmlFor="step-approval" className="text-sm font-medium">
                    Needs approval
                    <span className="block text-xs font-normal text-muted-foreground">
                        Waits for the owner’s OK before it runs.
                    </span>
                </label>
                <Switch
                    id="step-approval"
                    checked={step.approval}
                    disabled={off}
                    onCheckedChange={(v) => onPatch({ approval: v })}
                />
            </div>

            <Rows
                key={`matrix-${step.id}`}
                label="Matrix"
                rows={step.matrix}
                disabled={off}
                onChange={(rows) => onPatch({ matrix: rows })}
                keyPlaceholder="shop"
                valuePlaceholder="a, b, c or ${{ steps.x.outputs.y }}"
                hint="One run of the step for each value."
            />

            <fieldset className="flex flex-col gap-1.5" data-test="needs">
                <legend className="text-sm font-medium">Needs</legend>
                {others.length === 0 && (
                    <p className="text-xs text-muted-foreground">
                        No other steps yet.
                    </p>
                )}
                {others.map((o) => {
                    const on = step.needs.includes(o.id);
                    const loop = !on && wouldCycle(steps, o.id, step.id);

                    return (
                        <label
                            key={o.id}
                            className="flex items-center gap-2 text-sm"
                        >
                            <Checkbox
                                checked={on}
                                disabled={off || loop}
                                onCheckedChange={(v) => onNeeds(o.id, v === true)}
                            />
                            <span className="font-mono text-xs">{o.id}</span>
                            {loop && (
                                <span className="text-xs text-muted-foreground">
                                    (would make a loop)
                                </span>
                            )}
                        </label>
                    );
                })}
                <span className="text-xs text-muted-foreground">
                    Drawing an edge on the canvas does the same.
                </span>
            </fieldset>
        </section>
    );
}
