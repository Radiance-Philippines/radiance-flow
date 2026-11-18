import { router } from '@/lib/router';
import type { ColumnDef } from '@tanstack/react-table';
import {
    ArrowDownToLine,
    ArrowLeft,
    ArrowRight,
    ArrowUpFromLine,
    Check,
    KeyRound,
    PackageOpen,
    Plus,
    ScrollText,
    Trash2,
    Webhook,
    X,
} from 'lucide-react';
import { useState } from 'react';
import { DataTable } from '@/components/data-table';
import {
    ConfirmDialog,
    fAgo,
    FlowShell,
    Unavailable,
    useOwner,
} from '@/components/flow/flow-ui';
import type {
    Answer,
    Delivery,
    Hook,
    Outbound,
    Paged,
} from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { Pills } from '@/components/pills';
import {
    CopyLine,
    Field,
    FieldError,
    StepRail,
} from '@/components/network-ui';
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
import { Textarea } from '@/components/ui/textarea';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { cn } from '@/lib/utils';
import flow from '@/lib/routes';

const EVENTS = [
    'job.failed',
    'job.completed',
    'pipeline.succeeded',
    'pipeline.failed',
    'batch.finished',
    'runner.offline',
    'alert',
];

const targetOf = (h: Hook) =>
    h.pipeline
        ? `pipeline ${h.pipeline}`
        : h.repo
          ? `repo ${h.repo}`
          : `job ${h.job?.name ?? '?'}`;

function NewHook({ onClose }: { onClose: () => void }) {
    const [at, setAt] = useState(0);
    const [f, setF] = useState({
        name: '',
        target: 'pipeline',
        pipeline: '',
        jobName: '',
        queue: 'default',
        repo: '',
        auth: 'github',
        ratePerMin: '',
        paramMap: '',
    });
    const [errors, setErrors] = useState<Record<string, string>>({});
    const [busy, setBusy] = useState(false);
    const set = (k: keyof typeof f, v: string) =>
        setF((cur) => ({ ...cur, [k]: v }));
    const problem =
        at === 0
            ? f.name.trim() === ''
                ? 'Give the webhook a name.'
                : f.target === 'pipeline' && f.pipeline.trim() === ''
                  ? 'Name the pipeline it starts.'
                  : f.target === 'job' && f.jobName.trim() === ''
                    ? 'Name the job it starts.'
                    : f.target === 'repo' && !/^[\w.-]+\/[\w.-]+$/.test(f.repo)
                      ? 'The repo is owner/name.'
                      : null
            : f.ratePerMin !== '' && !/^\d+$/.test(f.ratePerMin)
              ? 'Calls a minute is a number.'
              : null;

    const save = () => {
        const paramMap = Object.fromEntries(
            f.paramMap
                .split('\n')
                .map((l) => l.trim())
                .filter(Boolean)
                .map((l) => {
                    const i = l.indexOf('=');

                    return i < 0
                        ? [l, '']
                        : [l.slice(0, i).trim(), l.slice(i + 1).trim()];
                }),
        );
        router.post(
            flow.webhooks.save.url(),
            {
                ...f,
                ratePerMin: f.ratePerMin === '' ? null : Number(f.ratePerMin),
                paramMap,
            },
            {
                preserveScroll: true,
                onStart: () => setBusy(true),
                onFinish: () => setBusy(false),
                onError: setErrors,
                onSuccess: onClose,
            },
        );
    };

    return (
        <div className="flex flex-col gap-4">
            <StepRail
                steps={['What it starts', 'How it is checked']}
                at={at}
                onPick={(i) => i <= at && setAt(i)}
            />
            {at === 0 ? (
                <>
                    <Field label="Name" htmlFor="wh-name" error={errors.name}>
                        <Input
                            id="wh-name"
                            value={f.name}
                            onChange={(e) => set('name', e.target.value)}
                            placeholder="github-push-site"
                        />
                    </Field>
                    <Field label="Starts">
                        <Select
                            value={f.target}
                            onValueChange={(v) => set('target', v)}
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="pipeline">
                                    One pipeline
                                </SelectItem>
                                <SelectItem value="job">One job</SelectItem>
                                <SelectItem value="repo">
                                    A repo’s pipelines (on push)
                                </SelectItem>
                            </SelectContent>
                        </Select>
                    </Field>
                    {f.target === 'pipeline' && (
                        <Field
                            label="Pipeline"
                            htmlFor="wh-pipe"
                            error={errors.pipeline}
                        >
                            <Input
                                id="wh-pipe"
                                value={f.pipeline}
                                onChange={(e) =>
                                    set('pipeline', e.target.value)
                                }
                            />
                        </Field>
                    )}
                    {f.target === 'job' && (
                        <div className="grid gap-4 sm:grid-cols-2">
                            <Field
                                label="Job name"
                                htmlFor="wh-job"
                                error={errors.jobName}
                            >
                                <Input
                                    id="wh-job"
                                    value={f.jobName}
                                    onChange={(e) =>
                                        set('jobName', e.target.value)
                                    }
                                />
                            </Field>
                            <Field label="Queue" htmlFor="wh-queue">
                                <Input
                                    id="wh-queue"
                                    value={f.queue}
                                    onChange={(e) =>
                                        set('queue', e.target.value)
                                    }
                                />
                            </Field>
                        </div>
                    )}
                    {f.target === 'repo' && (
                        <Field
                            label="Repo"
                            htmlFor="wh-repo"
                            hint="owner/name"
                            error={errors.repo}
                        >
                            <Input
                                id="wh-repo"
                                value={f.repo}
                                onChange={(e) => set('repo', e.target.value)}
                                placeholder="Radiance-Philippines/radianceph"
                            />
                        </Field>
                    )}
                </>
            ) : (
                <>
                    <Field label="Who may call it">
                        <Select
                            value={f.auth}
                            onValueChange={(v) => set('auth', v)}
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="github">
                                    GitHub (X-Hub-Signature-256)
                                </SelectItem>
                                <SelectItem value="radiance">
                                    Radiance (X-Radiance-Signature)
                                </SelectItem>
                                <SelectItem value="bearer">
                                    A bearer token
                                </SelectItem>
                            </SelectContent>
                        </Select>
                    </Field>
                    <Field
                        label="Calls per minute"
                        htmlFor="wh-rate"
                        hint="Leave empty for 30."
                    >
                        <Input
                            id="wh-rate"
                            inputMode="numeric"
                            value={f.ratePerMin}
                            onChange={(e) => set('ratePerMin', e.target.value)}
                        />
                    </Field>
                    <Field
                        label="Parameters from the body"
                        htmlFor="wh-map"
                        hint="One per line: parameter=path.in.body, e.g. sha=after"
                    >
                        <Textarea
                            id="wh-map"
                            className="font-mono"
                            rows={3}
                            value={f.paramMap}
                            onChange={(e) => set('paramMap', e.target.value)}
                        />
                    </Field>
                </>
            )}
            {problem && <FieldError error={problem} />}
            <FieldError error={errors.flow} />
            <div className="flex items-center justify-between">
                <Button
                    variant="outline"
                    disabled={at === 0}
                    onClick={() => setAt(0)}
                >
                    <ArrowLeft className="size-4" /> Back
                </Button>
                {at === 0 ? (
                    <Button disabled={!!problem} onClick={() => setAt(1)}>
                        Next <ArrowRight className="size-4" />
                    </Button>
                ) : (
                    <Button disabled={busy || !!problem} onClick={save}>
                        <Check className="size-4" />{' '}
                        {busy ? 'Creating…' : 'Create webhook'}
                    </Button>
                )}
            </div>
        </div>
    );
}

function NewTarget({ onClose }: { onClose: () => void }) {
    const [url, setUrl] = useState('');
    const [on, setOn] = useState<string[]>(['job.failed']);
    const [custom, setCustom] = useState('');
    const [description, setDescription] = useState('');
    const [errors, setErrors] = useState<Record<string, string>>({});
    const [busy, setBusy] = useState(false);
    const events = [...on, ...custom.split(/[\s,]+/).filter(Boolean)];
    const problem = !/^https:\/\/\S+$/.test(url)
        ? 'The address must start with https://'
        : events.length === 0
          ? 'Pick at least one event.'
          : null;

    return (
        <div className="flex flex-col gap-4">
            <Field
                label="Address Flow calls"
                htmlFor="ob-url"
                error={errors.url}
            >
                <Input
                    id="ob-url"
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                    placeholder="https://hooks.example.com/flow"
                />
            </Field>
            <Field label="Send when" error={errors.on}>
                <div className="flex flex-wrap gap-1.5">
                    {EVENTS.map((e) => {
                        const active = on.includes(e);

                        return (
                            <button
                                key={e}
                                type="button"
                                aria-pressed={active}
                                onClick={() =>
                                    setOn(
                                        active
                                            ? on.filter((x) => x !== e)
                                            : [...on, e],
                                    )
                                }
                                className={cn(
                                    'inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-xs font-medium',
                                    active
                                        ? 'border-[#f38a35] bg-[#f38a35] text-[#1b1d21]'
                                        : 'text-muted-foreground',
                                )}
                            >
                                {active && <Check className="size-3" />} {e}
                            </button>
                        );
                    })}
                </div>
            </Field>
            <Field
                label="Other events"
                htmlFor="ob-custom"
                hint="event:<topic>, pipeline.*; a trailing * matches a prefix"
            >
                <Input
                    id="ob-custom"
                    value={custom}
                    onChange={(e) => setCustom(e.target.value)}
                />
            </Field>
            <Field label="Note" htmlFor="ob-desc">
                <Input
                    id="ob-desc"
                    value={description}
                    onChange={(e) => setDescription(e.target.value)}
                />
            </Field>
            {problem && <FieldError error={problem} />}
            <FieldError error={errors.flow} />
            <Button
                className="self-start"
                disabled={busy || !!problem}
                onClick={() =>
                    router.post(
                        flow.webhooks.outbound.save.url(),
                        { url, on: events, description },
                        {
                            preserveScroll: true,
                            onStart: () => setBusy(true),
                            onFinish: () => setBusy(false),
                            onError: setErrors,
                            onSuccess: onClose,
                        },
                    )
                }
            >
                <Check className="size-4" /> {busy ? 'Adding…' : 'Add target'}
            </Button>
        </div>
    );
}

type Props = {
    hook: string | null;
    direction: 'inbound' | 'outbound';
    hooks?: Answer<Paged<Hook>>;
    outbound?: Answer<Paged<Outbound>>;
    deliveries?: Answer<Paged<Delivery>> | null;
};

export default function FlowWebhooks({
    hook,
    direction,
    hooks,
    outbound,
    deliveries,
}: Props) {
    const owner = useOwner();
    const reason = owner ? undefined : OWNER_ONLY_REASON;
    const [tab, setTab] = useState<'inbound' | 'outbound'>(direction);
    const [dialog, setDialog] = useState<'hook' | 'target' | null>(null);
    const [drop, setDrop] = useState<{
        kind: 'hook' | 'target';
        id: string;
        label: string;
    } | null>(null);
    const [rotate, setRotate] = useState<Hook | null>(null);
    const show = (id: string, dir: 'inbound' | 'outbound') =>
        router.get(
            flow.webhooks.index.url({ query: { hook: id, direction: dir } }),
            {},
            { preserveScroll: true, preserveState: true },
        );

    const hookColumns: ColumnDef<Hook>[] = [
        {
            id: 'name',
            header: 'Webhook',
            cell: ({ row: { original: h } }) => (
                <div className="flex min-w-0 flex-col">
                    <span className="font-medium">{h.name}</span>
                    <span className="text-xs text-muted-foreground">
                        {targetOf(h)}
                    </span>
                </div>
            ),
        },
        {
            id: 'url',
            header: 'URL',
            cell: ({ row: { original: h } }) =>
                h.url ? (
                    <div
                        className="max-w-sm"
                        onClick={(e) => e.stopPropagation()}
                    >
                        <CopyLine label="" text={h.url} />
                    </div>
                ) : (
                    '—'
                ),
        },
        {
            id: 'auth',
            header: 'Check',
            cell: ({ row }) =>
                (row.original.auth ?? '')
                    .replace('HOOK_AUTH_', '')
                    .toLowerCase() || 'github',
        },
        {
            id: 'last',
            header: 'Last call',
            cell: ({ row }) =>
                row.original.lastAt
                    ? `${fAgo(row.original.lastAt)} (${row.original.lastStatus})`
                    : 'never',
        },
        {
            id: 'actions',
            header: '',
            cell: ({ row: { original: h } }) => (
                <div
                    className="flex flex-wrap gap-1.5"
                    onClick={(e) => e.stopPropagation()}
                >
                    <Button
                        size="sm"
                        variant="outline"
                        onClick={() => show(h.id, 'inbound')}
                    >
                        <ScrollText className="size-4" /> Deliveries
                    </Button>
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={!owner}
                        title={reason}
                        onClick={() => setRotate(h)}
                    >
                        <KeyRound className="size-4" /> Rotate secret
                    </Button>
                    <Button
                        size="sm"
                        variant="ghost"
                        disabled={!owner}
                        title={reason}
                        aria-label={`Delete ${h.name}`}
                        onClick={() =>
                            setDrop({
                                kind: 'hook',
                                id: h.id,
                                label: h.name ?? h.id,
                            })
                        }
                    >
                        <Trash2 className="size-4" />
                    </Button>
                </div>
            ),
        },
    ];

    const outColumns: ColumnDef<Outbound>[] = [
        {
            id: 'url',
            header: 'Target',
            cell: ({ row: { original: o } }) => (
                <div className="flex min-w-0 flex-col">
                    <span className="font-mono text-xs break-all">{o.url}</span>
                    <span className="text-xs text-muted-foreground">
                        {o.description}
                    </span>
                </div>
            ),
        },
        {
            id: 'on',
            header: 'Sends',
            cell: ({ row: { original: o } }) => (
                <div className="flex flex-wrap gap-1">
                    {(o.on ?? []).map((e) => (
                        <span
                            key={e}
                            className="rounded-full border bg-muted px-2 py-0.5 text-xs"
                        >
                            {e}
                        </span>
                    ))}
                </div>
            ),
        },
        {
            id: 'actions',
            header: '',
            cell: ({ row: { original: o } }) => (
                <div
                    className="flex flex-wrap gap-1.5"
                    onClick={(e) => e.stopPropagation()}
                >
                    <Button
                        size="sm"
                        variant="outline"
                        onClick={() => show(o.id, 'outbound')}
                    >
                        <ScrollText className="size-4" /> Deliveries
                    </Button>
                    <Button
                        size="sm"
                        variant="ghost"
                        disabled={!owner}
                        title={reason}
                        aria-label="Delete target"
                        onClick={() =>
                            setDrop({
                                kind: 'target',
                                id: o.id,
                                label: o.url ?? o.id,
                            })
                        }
                    >
                        <Trash2 className="size-4" />
                    </Button>
                </div>
            ),
        },
    ];

    const deliveryColumns: ColumnDef<Delivery>[] = [
        { id: 'at', header: 'When', cell: ({ row }) => fAgo(row.original.at) },
        {
            id: 'status',
            header: 'HTTP',
            cell: ({ row }) => row.original.status || '—',
        },
        {
            id: 'outcome',
            header: 'Outcome',
            cell: ({ row }) => row.original.outcome,
        },
        {
            id: 'ref',
            header: 'Job or run',
            cell: ({ row }) => (
                <span className="font-mono text-xs">
                    {row.original.ref?.slice(-10) || '—'}
                </span>
            ),
        },
    ];

    const emptyBox = (title: string, text: string) => (
        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
            <PackageOpen className="size-8" />
            <p className="font-medium text-foreground">{title}</p>
            <p>{text}</p>
        </div>
    );

    return (
        <FlowShell
            title="Webhooks"
            description="Inbound hooks start a job or pipeline; outbound targets are told when something changes. A secret is shown once, when it is made."
            ownerWhat="create, rotate or delete webhooks"
            waiting={hooks === undefined}
            actions={
                tab === 'inbound' ? (
                    <Button
                        disabled={!owner}
                        title={reason}
                        onClick={() => setDialog('hook')}
                    >
                        <Plus className="size-4" /> New webhook
                    </Button>
                ) : (
                    <Button
                        disabled={!owner}
                        title={reason}
                        onClick={() => setDialog('target')}
                    >
                        <Plus className="size-4" /> Add outbound target
                    </Button>
                )
            }
        >
            <Pills
                id="flow-hooks-tab"
                label="Direction"
                value={tab}
                onChange={setTab}
                items={[
                    {
                        value: 'inbound',
                        title: 'Inbound',
                        icon: ArrowDownToLine,
                    },
                    {
                        value: 'outbound',
                        title: 'Outbound',
                        icon: ArrowUpFromLine,
                    },
                ]}
            />

            {tab === 'inbound' ? (
                isError(hooks) ? (
                    <Unavailable answer={hooks} />
                ) : (
                    <DataTable
                        page={hooks}
                        only={['hooks']}
                        columns={hookColumns}
                        getRowId={(h) => h.id}
                        search={false}
                        noun={['webhook', 'webhooks']}
                        empty={emptyBox(
                            'No inbound webhooks',
                            'Press New webhook to get a URL that starts a job or pipeline.',
                        )}
                        renderCard={(h) => (
                            <div className="flex flex-col gap-2 rounded-xl border bg-card p-3 text-sm">
                                <span className="font-medium">{h.name}</span>
                                <span className="text-xs text-muted-foreground">
                                    {targetOf(h)}
                                </span>
                                {h.url && <CopyLine label="URL" text={h.url} />}
                                <div className="flex flex-wrap gap-1.5">
                                    <Button
                                        size="sm"
                                        variant="outline"
                                        onClick={() => show(h.id, 'inbound')}
                                    >
                                        <ScrollText className="size-4" />{' '}
                                        Deliveries
                                    </Button>
                                    <Button
                                        size="sm"
                                        variant="outline"
                                        disabled={!owner}
                                        title={reason}
                                        onClick={() => setRotate(h)}
                                    >
                                        <KeyRound className="size-4" /> Rotate
                                        secret
                                    </Button>
                                    <Button
                                        size="sm"
                                        variant="outline"
                                        disabled={!owner}
                                        title={reason}
                                        aria-label={`Delete ${h.name}`}
                                        onClick={() =>
                                            setDrop({
                                                kind: 'hook',
                                                id: h.id,
                                                label: h.name ?? h.id,
                                            })
                                        }
                                    >
                                        <Trash2 className="size-4" /> Delete
                                    </Button>
                                </div>
                            </div>
                        )}
                    />
                )
            ) : isError(outbound) ? (
                <Unavailable answer={outbound} />
            ) : (
                <DataTable
                    page={outbound}
                    only={['outbound']}
                    columns={outColumns}
                    getRowId={(o) => o.id}
                    search={false}
                    noun={['target', 'targets']}
                    empty={emptyBox(
                        'No outbound targets',
                        'Add an address and the events Flow should tell it about.',
                    )}
                />
            )}

            {hook && (
                <section className="flex flex-col gap-3" data-test="deliveries">
                    <div className="flex items-center justify-between gap-2">
                        <h2 className="flex items-center gap-2 text-base font-medium">
                            <Webhook className="size-4" /> Deliveries
                        </h2>
                        <Button
                            size="sm"
                            variant="ghost"
                            onClick={() =>
                                router.get(
                                    flow.webhooks.index.url(),
                                    {},
                                    { preserveScroll: true },
                                )
                            }
                        >
                            <X className="size-4" /> Close
                        </Button>
                    </div>
                    {isError(deliveries) ? (
                        <Unavailable answer={deliveries} />
                    ) : (
                        <DataTable
                            page={deliveries ?? undefined}
                            only={['deliveries']}
                            columns={deliveryColumns}
                            getRowId={(d) => d.id}
                            search={false}
                            noun={['delivery', 'deliveries']}
                            empty={
                                <p className="px-4 py-10 text-center text-sm text-muted-foreground">
                                    Nothing has called this yet.
                                </p>
                            }
                        />
                    )}
                </section>
            )}

            <Dialog
                open={dialog !== null}
                onOpenChange={(o) => !o && setDialog(null)}
            >
                <DialogContent className="scroll-thin max-h-[90vh] overflow-y-auto sm:max-w-xl">
                    <DialogHeader>
                        <DialogTitle>
                            {dialog === 'hook'
                                ? 'New inbound webhook'
                                : 'Add an outbound target'}
                        </DialogTitle>
                        <DialogDescription>
                            {dialog === 'hook'
                                ? 'Flow gives you its URL and a secret, once.'
                                : 'Flow signs each call with a secret it shows once.'}
                        </DialogDescription>
                    </DialogHeader>
                    {dialog === 'hook' ? (
                        <NewHook onClose={() => setDialog(null)} />
                    ) : dialog === 'target' ? (
                        <NewTarget onClose={() => setDialog(null)} />
                    ) : null}
                </DialogContent>
            </Dialog>
            <ConfirmDialog
                open={drop !== null}
                onOpenChange={(o) => !o && setDrop(null)}
                title={`Delete ${drop?.label}?`}
                confirm="Delete"
                icon={<Trash2 className="size-4" />}
                onConfirm={() =>
                    drop &&
                    router.delete(
                        drop.kind === 'hook'
                            ? flow.webhooks.destroy.url({ id: drop.id })
                            : flow.webhooks.outbound.destroy.url({
                                  id: drop.id,
                              }),
                        { preserveScroll: true },
                    )
                }
            >
                {drop?.kind === 'hook'
                    ? 'Its URL stops working at once.'
                    : 'Flow stops calling this address.'}{' '}
                This can’t be undone.
            </ConfirmDialog>
            <ConfirmDialog
                open={rotate !== null}
                onOpenChange={(o) => !o && setRotate(null)}
                destructive={false}
                title={`Rotate the secret of ${rotate?.name}?`}
                confirm="Rotate the secret"
                icon={<KeyRound className="size-4" />}
                onConfirm={() =>
                    rotate &&
                    router.post(
                        flow.webhooks.rotate.url({ id: rotate.id }),
                        {},
                        { preserveScroll: true },
                    )
                }
            >
                The old secret stops working at once. The new one is shown once.
            </ConfirmDialog>
        </FlowShell>
    );
}
