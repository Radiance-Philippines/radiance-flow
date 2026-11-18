import { ArrowLeft, ArrowRight, Check, Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';
import { Field, StepRail } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { cn } from '@/lib/utils';

type Param = {
    name: string;
    type: 'string' | 'int' | 'bool' | 'choice';
    def: string;
    choices: string;
    required: boolean;
};
type Step = {
    id: string;
    job: string;
    queue: string;
    needs: string[];
    approval: boolean;
};

const STEPS = ['Name', 'Parameters', 'Steps', 'Review'];
const NAME = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const STEP_ID = /^[a-z0-9_-]{1,64}$/;
const q = (s: string) => JSON.stringify(s);

/** The pipeline the answers describe, as YAML (the document Flow reads; README of radiance-flow-pipelines) */
export function buildYaml(
    name: string,
    description: string,
    params: Param[],
    steps: Step[],
): string {
    const out = [`name: ${name}`];

    if (description.trim()) {
        out.push(`description: ${q(description.trim())}`);
    }

    if (params.length > 0) {
        out.push('params:');

        for (const p of params) {
            out.push(`  ${p.name}:`, `    type: ${p.type}`);

            if (p.type === 'choice') {
                out.push(
                    `    choices: [${p.choices
                        .split(',')
                        .map((c) => q(c.trim()))
                        .filter((c) => c !== '""')
                        .join(', ')}]`,
                );
            }

            if (p.def !== '') {
                out.push(`    default: ${q(p.def)}`);
            }

            if (p.required) {
                out.push('    required: true');
            }
        }
    }

    out.push('steps:');

    for (const s of steps) {
        out.push(`  ${s.id}:`, `    job: ${s.job}`);

        if (s.queue.trim()) {
            out.push(`    queue: ${s.queue.trim()}`);
        }

        if (s.needs.length > 0) {
            out.push(`    needs: [${s.needs.join(', ')}]`);
        }

        if (s.approval) {
            out.push('    approval: true');
        }
    }

    return `${out.join('\n')}\n`;
}

/** A step-by-step way to write a pipeline (Back / Next). It only produces YAML; the YAML stays the source of truth. */
export function PipelineWizard({
    open,
    onOpenChange,
    onYaml,
}: {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    onYaml: (yaml: string) => void;
}) {
    const [at, setAt] = useState(0);
    const [name, setName] = useState('');
    const [description, setDescription] = useState('');
    const [params, setParams] = useState<Param[]>([]);
    const [steps, setSteps] = useState<Step[]>([
        { id: 'build', job: '', queue: '', needs: [], approval: false },
    ]);

    const problems: string[][] = [
        NAME.test(name)
            ? []
            : [
                  'The name uses lowercase letters, digits, dots, dashes and underscores, and starts with a letter or digit.',
              ],
        params.flatMap((p) => [
            ...(/^[a-z_][a-z0-9_]*$/i.test(p.name)
                ? []
                : [
                      `Parameter “${p.name || '…'}” needs a name made of letters, digits and underscores.`,
                  ]),
            ...(p.type === 'choice' && p.choices.trim() === ''
                ? [`Parameter ${p.name} needs its choices.`]
                : []),
            ...(p.type === 'int' && p.def !== '' && !/^-?\d+$/.test(p.def)
                ? [`Parameter ${p.name}: the default must be a whole number.`]
                : []),
            ...(p.type === 'bool' &&
            p.def !== '' &&
            !['true', 'false'].includes(p.def)
                ? [`Parameter ${p.name}: the default is true or false.`]
                : []),
        ]),
        [
            ...(steps.length === 0 ? ['Add at least one step.'] : []),
            ...steps.flatMap((s) => [
                ...(STEP_ID.test(s.id)
                    ? []
                    : [
                          `Step “${s.id || '…'}” needs an id of lowercase letters, digits, dash or underscore.`,
                      ]),
                ...(s.job.trim() === ''
                    ? [`Step ${s.id} needs the job it runs.`]
                    : []),
            ]),
            ...(new Set(steps.map((s) => s.id)).size === steps.length
                ? []
                : ['Two steps have the same id.']),
        ],
        [],
    ];
    const here = problems[at];

    const yaml = buildYaml(name, description, params, steps);
    const finish = () => {
        onYaml(yaml);
        onOpenChange(false);
        setAt(0);
    };

    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent className="scroll-thin max-h-[90vh] overflow-y-auto sm:max-w-2xl">
                <DialogHeader>
                    <DialogTitle>Write a pipeline step by step</DialogTitle>
                    <DialogDescription>
                        It writes the YAML for you. You can change the YAML
                        afterwards; it is what Flow runs.
                    </DialogDescription>
                </DialogHeader>
                <StepRail
                    steps={STEPS}
                    at={at}
                    onPick={(i) => i <= at && setAt(i)}
                />

                {at === 0 && (
                    <div className="flex flex-col gap-4">
                        <Field
                            label="Name"
                            htmlFor="wz-name"
                            hint="Lowercase, e.g. site-snapshot"
                        >
                            <Input
                                id="wz-name"
                                value={name}
                                onChange={(e) => setName(e.target.value)}
                                placeholder="my-pipeline"
                            />
                        </Field>
                        <Field label="What it does" htmlFor="wz-desc">
                            <Input
                                id="wz-desc"
                                value={description}
                                onChange={(e) => setDescription(e.target.value)}
                            />
                        </Field>
                    </div>
                )}

                {at === 1 && (
                    <div className="flex flex-col gap-3">
                        <p className="text-sm text-muted-foreground">
                            Parameters are asked for when someone presses Run.
                            Skip this step if the pipeline needs none.
                        </p>
                        {params.map((p, i) => (
                            <div
                                key={i}
                                className="flex flex-col gap-3 rounded-xl border p-3"
                            >
                                <div className="grid gap-3 sm:grid-cols-3">
                                    <Field label="Name">
                                        <Input
                                            value={p.name}
                                            onChange={(e) =>
                                                setParams(
                                                    params.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  name: e.target
                                                                      .value,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />
                                    </Field>
                                    <Field label="Type">
                                        <Select
                                            value={p.type}
                                            onValueChange={(v) =>
                                                setParams(
                                                    params.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  type: v as Param['type'],
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        >
                                            <SelectTrigger className="w-full">
                                                <SelectValue />
                                            </SelectTrigger>
                                            <SelectContent>
                                                {[
                                                    'string',
                                                    'int',
                                                    'bool',
                                                    'choice',
                                                ].map((t) => (
                                                    <SelectItem
                                                        key={t}
                                                        value={t}
                                                    >
                                                        {t}
                                                    </SelectItem>
                                                ))}
                                            </SelectContent>
                                        </Select>
                                    </Field>
                                    <Field label="Default">
                                        <Input
                                            value={p.def}
                                            onChange={(e) =>
                                                setParams(
                                                    params.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  def: e.target
                                                                      .value,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />
                                    </Field>
                                </div>
                                {p.type === 'choice' && (
                                    <Field
                                        label="Choices"
                                        hint="Separated by commas"
                                    >
                                        <Input
                                            value={p.choices}
                                            onChange={(e) =>
                                                setParams(
                                                    params.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  choices:
                                                                      e.target
                                                                          .value,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />
                                    </Field>
                                )}
                                <div className="flex items-center justify-between">
                                    <label className="flex items-center gap-2 text-sm">
                                        <Switch
                                            checked={p.required}
                                            onCheckedChange={(v) =>
                                                setParams(
                                                    params.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  required: v,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />{' '}
                                        Required
                                    </label>
                                    <Button
                                        size="sm"
                                        variant="ghost"
                                        onClick={() =>
                                            setParams(
                                                params.filter(
                                                    (_, j) => j !== i,
                                                ),
                                            )
                                        }
                                    >
                                        <Trash2 className="size-4" /> Remove
                                    </Button>
                                </div>
                            </div>
                        ))}
                        <Button
                            variant="outline"
                            className="self-start"
                            onClick={() =>
                                setParams([
                                    ...params,
                                    {
                                        name: '',
                                        type: 'string',
                                        def: '',
                                        choices: '',
                                        required: false,
                                    },
                                ])
                            }
                        >
                            <Plus className="size-4" /> Add a parameter
                        </Button>
                    </div>
                )}

                {at === 2 && (
                    <div className="flex flex-col gap-3">
                        <p className="text-sm text-muted-foreground">
                            Each step runs one job. A step starts when the steps
                            it needs have finished.
                        </p>
                        {steps.map((s, i) => (
                            <div
                                key={i}
                                className="flex flex-col gap-3 rounded-xl border p-3"
                            >
                                <div className="grid gap-3 sm:grid-cols-3">
                                    <Field label="Step id">
                                        <Input
                                            value={s.id}
                                            onChange={(e) =>
                                                setSteps(
                                                    steps.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  id: e.target
                                                                      .value,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />
                                    </Field>
                                    <Field label="Job it runs">
                                        <Input
                                            value={s.job}
                                            placeholder="example.build"
                                            onChange={(e) =>
                                                setSteps(
                                                    steps.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  job: e.target
                                                                      .value,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />
                                    </Field>
                                    <Field label="Queue">
                                        <Input
                                            value={s.queue}
                                            placeholder="default"
                                            onChange={(e) =>
                                                setSteps(
                                                    steps.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  queue: e
                                                                      .target
                                                                      .value,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />
                                    </Field>
                                </div>
                                {i > 0 && (
                                    <Field label="Needs">
                                        <div className="flex flex-wrap gap-1.5">
                                            {steps.slice(0, i).map((o) => {
                                                const on = s.needs.includes(
                                                    o.id,
                                                );

                                                return (
                                                    <button
                                                        key={o.id}
                                                        type="button"
                                                        aria-pressed={on}
                                                        onClick={() =>
                                                            setSteps(
                                                                steps.map(
                                                                    (x, j) =>
                                                                        j === i
                                                                            ? {
                                                                                  ...x,
                                                                                  needs: on
                                                                                      ? x.needs.filter(
                                                                                            (
                                                                                                n,
                                                                                            ) =>
                                                                                                n !==
                                                                                                o.id,
                                                                                        )
                                                                                      : [
                                                                                            ...x.needs,
                                                                                            o.id,
                                                                                        ],
                                                                              }
                                                                            : x,
                                                                ),
                                                            )
                                                        }
                                                        className={cn(
                                                            'inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-xs font-medium',
                                                            on
                                                                ? 'border-[#f38a35] bg-[#f38a35] text-[#1b1d21]'
                                                                : 'text-muted-foreground',
                                                        )}
                                                    >
                                                        {on && (
                                                            <Check className="size-3" />
                                                        )}{' '}
                                                        {o.id || '…'}
                                                    </button>
                                                );
                                            })}
                                        </div>
                                    </Field>
                                )}
                                <div className="flex items-center justify-between">
                                    <label className="flex items-center gap-2 text-sm">
                                        <Switch
                                            checked={s.approval}
                                            onCheckedChange={(v) =>
                                                setSteps(
                                                    steps.map((x, j) =>
                                                        j === i
                                                            ? {
                                                                  ...x,
                                                                  approval: v,
                                                              }
                                                            : x,
                                                    ),
                                                )
                                            }
                                        />{' '}
                                        Wait for the owner’s approval first
                                    </label>
                                    <Button
                                        size="sm"
                                        variant="ghost"
                                        disabled={steps.length === 1}
                                        onClick={() =>
                                            setSteps(
                                                steps.filter((_, j) => j !== i),
                                            )
                                        }
                                    >
                                        <Trash2 className="size-4" /> Remove
                                    </Button>
                                </div>
                            </div>
                        ))}
                        <Button
                            variant="outline"
                            className="self-start"
                            onClick={() =>
                                setSteps([
                                    ...steps,
                                    {
                                        id: `step${steps.length + 1}`,
                                        job: '',
                                        queue: '',
                                        needs: [],
                                        approval: false,
                                    },
                                ])
                            }
                        >
                            <Plus className="size-4" /> Add a step
                        </Button>
                    </div>
                )}

                {at === 3 && (
                    <div className="flex flex-col gap-2">
                        <p className="text-sm text-muted-foreground">
                            This is the YAML. Use it, then Validate and Save in
                            the editor.
                        </p>
                        <pre
                            className="scroll-thin max-h-72 overflow-auto rounded-lg border bg-muted/60 p-3 font-mono text-xs"
                            data-test="wizard-yaml"
                        >
                            {yaml}
                        </pre>
                    </div>
                )}

                {here.length > 0 && (
                    <ul
                        role="alert"
                        className="list-disc pl-5 text-sm text-red-600 dark:text-red-400"
                    >
                        {here.map((e) => (
                            <li key={e}>{e}</li>
                        ))}
                    </ul>
                )}

                <div className="flex items-center justify-between">
                    <Button
                        variant="outline"
                        disabled={at === 0}
                        onClick={() => setAt(at - 1)}
                    >
                        <ArrowLeft className="size-4" /> Back
                    </Button>
                    {at < STEPS.length - 1 ? (
                        <Button
                            disabled={here.length > 0}
                            onClick={() => setAt(at + 1)}
                        >
                            Next <ArrowRight className="size-4" />
                        </Button>
                    ) : (
                        <Button onClick={finish}>
                            <Check className="size-4" /> Use this YAML
                        </Button>
                    )}
                </div>
            </DialogContent>
        </Dialog>
    );
}
