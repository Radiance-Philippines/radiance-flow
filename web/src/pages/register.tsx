import { Link } from '@/components/link';
import { router } from '@/lib/router';
import {
    ArrowLeft,
    ArrowRight,
    Check,
    Clock,
    Cpu,
    Hourglass,
    KeyRound,
    Loader2,
    ShieldAlert,
    ThumbsDown,
    ThumbsUp,
    TimerOff,
} from 'lucide-react';
import { useEffect, useState } from 'react';
import {
    flowJson,
    FlowShell,
    fWhen,
    SecretFields,
    StateBadge,
    stateKey,
    useFlashSecret,
    useOwner,
} from '@/components/flow/flow-ui';
import { KINDS } from '@/components/flow/runner-bits';
import type { Runner } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import {
    Callout,
    Field,
    FieldError,
    StepRail,
} from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { cn } from '@/lib/utils';
import flow from '@/lib/routes';

const STEPS = ['Kind', 'Details', 'Code', 'Waiting', 'Approve'];
const KIND_HELP: Record<string, string> = {
    RUNNER_KIND_MACHINE:
        'A computer you control (ribs02, store-vps). You run one command on it.',
    RUNNER_KIND_STREAM:
        'An app that connects to Flow itself and takes jobs from the work stream (store-loco).',
    RUNNER_KIND_HTTPS:
        'A website Flow calls over HTTPS (Hostinger). Flow signs each call with a secret.',
};

export default function FlowRegister() {
    const owner = useOwner();
    const [secret, clear] = useFlashSecret();
    const [at, setAt] = useState(0);
    const [kind, setKind] = useState('RUNNER_KIND_MACHINE');
    const [f, setF] = useState({
        name: '',
        labels: '',
        queues: '',
        jobNames: '',
        capacity: '',
        url: '',
    });
    const [errors, setErrors] = useState<Record<string, string>>({});
    const [busy, setBusy] = useState(false);
    const [runner, setRunner] = useState<Runner | null>(null);
    const [now, setNow] = useState(() => Date.now());
    const [answered, setAnswered] = useState<'approve' | 'reject' | null>(null);
    const https = kind === 'RUNNER_KIND_HTTPS';
    const set = (k: keyof typeof f, v: string) =>
        setF((cur) => ({ ...cur, [k]: v }));
    const expiresAt = num(secret?.expiresAt);
    const expired =
        !https && expiresAt > 0 && now > expiresAt && runner === null;

    // the secret arrived from the server: on to the Code step
    useEffect(() => {
        if (secret && at === 1) {
            setAt(2);
        }
    }, [secret, at]);

    useEffect(() => {
        const t = setInterval(() => setNow(Date.now()), 1000);

        return () => clearInterval(t);
    }, []);

    // Waiting: has the runner come yet? every 3 s
    const name = secret?.name ?? f.name;
    useEffect(() => {
        if (at < 3 || !name) {
            return;
        }

        let stop = false;
        const look = async () => {
            const r = await flowJson<{ runner: Runner | null }>(
                flow.runners.lookup.url({ query: { name } }),
            ).catch(() => null);

            if (!stop && r?.ok) {
                setRunner(r.data.runner);
            }
        };
        void look();
        const t = setInterval(() => void look(), 3000);

        return () => {
            stop = true;
            clearInterval(t);
        };
    }, [at, name, answered]);

    const problem =
        at === 1
            ? !/^[A-Za-z0-9._-]+$/.test(f.name)
                ? 'Name it with letters, digits, dot, dash or underscore (no spaces).'
                : https && !/^https:\/\/\S+$/.test(f.url)
                  ? 'The site address must start with https://'
                  : f.capacity !== '' && !/^[1-9]\d*$/.test(f.capacity)
                    ? 'Capacity is a whole number, 1 or more.'
                    : null
            : null;

    const make = () =>
        router.post(
            https
                ? flow.runners.https.store.url()
                : flow.runners.registrations.store.url(),
            {
                kind,
                ...f,
                capacity: f.capacity === '' ? null : Number(f.capacity),
            },
            {
                preserveScroll: true,
                preserveState: true,
                onStart: () => {
                    setBusy(true);
                    setErrors({});
                },
                onFinish: () => setBusy(false),
                onError: setErrors,
            },
        );

    const decide = (action: 'approve' | 'reject') =>
        runner &&
        router.post(
            flow.runners.action.url({ id: runner.id }),
            { action },
            {
                preserveScroll: true,
                preserveState: true,
                onSuccess: () => setAnswered(action),
            },
        );

    const key = stateKey(runner?.state);

    return (
        <FlowShell
            title="Register a runner"
            description="Five short steps: pick the kind, describe it, get its one-time code, wait for it, then approve it."
            ownerWhat="register runners"
            secretDialog={false}
            actions={
                <Button variant="outline" asChild>
                    <Link href={flow.runners.index()}>
                        <ArrowLeft className="size-4" /> All runners
                    </Link>
                </Button>
            }
        >
            <div
                className="flex w-full flex-col gap-5 rounded-xl border bg-card p-5"
                data-test="register"
            >
                <StepRail
                    steps={STEPS}
                    at={at}
                    onPick={(i) => i < at && at < 3 && setAt(i)}
                />

                {at === 0 && (
                    <div className="grid gap-3 md:grid-cols-3">
                        {Object.entries(KINDS).map(([value, k]) => (
                            <button
                                key={value}
                                type="button"
                                aria-pressed={kind === value}
                                onClick={() => setKind(value)}
                                className={cn(
                                    'flex flex-col items-start gap-2 rounded-xl border-2 p-4 text-left',
                                    kind === value
                                        ? 'border-[#f38a35] bg-[#f38a35]/10'
                                        : 'border-border',
                                )}
                            >
                                <span className="flex items-center gap-2 font-medium">
                                    <k.icon className="size-5" /> {k.label}
                                </span>
                                <span className="text-sm text-muted-foreground">
                                    {KIND_HELP[value]}
                                </span>
                            </button>
                        ))}
                    </div>
                )}

                {at === 1 && (
                    <div className="grid gap-4 md:grid-cols-2">
                        <Field
                            label="Name"
                            htmlFor="rg-name"
                            error={errors.name}
                            hint="Shown in Flow, e.g. ribs02"
                        >
                            <Input
                                id="rg-name"
                                value={f.name}
                                onChange={(e) => set('name', e.target.value)}
                            />
                        </Field>
                        {https ? (
                            <Field
                                label="Site address"
                                htmlFor="rg-url"
                                error={errors.url}
                                hint="Flow calls <address>/_flow/run, or the full address you give."
                            >
                                <Input
                                    id="rg-url"
                                    value={f.url}
                                    onChange={(e) => set('url', e.target.value)}
                                    placeholder="https://posv3.radianceph.com"
                                />
                            </Field>
                        ) : (
                            <Field
                                label="Capacity"
                                htmlFor="rg-cap"
                                error={errors.capacity}
                                hint="Jobs at once. Empty = 1."
                            >
                                <Input
                                    id="rg-cap"
                                    inputMode="numeric"
                                    placeholder="1"
                                    value={f.capacity}
                                    onChange={(e) =>
                                        set('capacity', e.target.value)
                                    }
                                />
                            </Field>
                        )}
                        <Field
                            label="Labels"
                            htmlFor="rg-labels"
                            hint="Jobs can ask for a label (runs_on). Separate with commas."
                        >
                            <Input
                                id="rg-labels"
                                value={f.labels}
                                onChange={(e) => set('labels', e.target.value)}
                                placeholder="ribs02, build"
                            />
                        </Field>
                        <Field
                            label="Queues"
                            htmlFor="rg-queues"
                            hint="Empty = every queue."
                        >
                            <Input
                                id="rg-queues"
                                value={f.queues}
                                onChange={(e) => set('queues', e.target.value)}
                                placeholder="ribs, admin"
                            />
                        </Field>
                        <Field
                            label="Job names"
                            htmlFor="rg-jobs"
                            hint="Empty = every job."
                        >
                            <Input
                                id="rg-jobs"
                                value={f.jobNames}
                                onChange={(e) =>
                                    set('jobNames', e.target.value)
                                }
                                placeholder="ribs.backup"
                            />
                        </Field>
                        {https && (
                            <Field
                                label="Capacity"
                                htmlFor="rg-cap2"
                                error={errors.capacity}
                                hint="Empty = 3."
                            >
                                <Input
                                    id="rg-cap2"
                                    inputMode="numeric"
                                    placeholder="3"
                                    value={f.capacity}
                                    onChange={(e) =>
                                        set('capacity', e.target.value)
                                    }
                                />
                            </Field>
                        )}
                    </div>
                )}

                {at === 2 && secret && (
                    <div className="flex flex-col gap-4">
                        <SecretFields secret={secret} />
                        {https ? (
                            <Callout
                                tone="info"
                                icon={KeyRound}
                                title="Put the signing secret on the site"
                            >
                                <p>
                                    The site checks Flow’s calls with this
                                    secret. Store it in the site’s settings
                                    before you go on.
                                </p>
                            </Callout>
                        ) : (
                            <Callout
                                tone="info"
                                icon={ShieldAlert}
                                title="The code never goes on the command line"
                            >
                                <p>
                                    Run the command on the machine. It asks for
                                    the code and reads it from stdin, so it
                                    doesn’t land in shell history or the process
                                    list. Paste the code when it asks.
                                </p>
                            </Callout>
                        )}
                        {!https && expiresAt > 0 && (
                            <p className="flex items-center gap-2 text-sm text-muted-foreground">
                                <Clock className="size-4" /> The code is good
                                for one hour: until {fWhen(expiresAt)}.
                            </p>
                        )}
                    </div>
                )}

                {at === 3 && (
                    <div className="flex flex-col gap-3">
                        {expired ? (
                            <Callout
                                tone="error"
                                icon={TimerOff}
                                title="The code expired"
                            >
                                <p>
                                    It was good for one hour. Go back and make a
                                    new one.
                                </p>
                            </Callout>
                        ) : runner ? (
                            <Callout
                                tone="ok"
                                icon={Check}
                                title={`${runner.name} has arrived`}
                            >
                                <p>
                                    It is{' '}
                                    <StateBadge
                                        runner
                                        idle
                                        state={runner.state}
                                    />
                                    . Go on to approve it.
                                </p>
                            </Callout>
                        ) : (
                            <p
                                className="flex items-center gap-2 text-sm"
                                role="status"
                                data-test="waiting"
                            >
                                <Loader2 className="size-4 animate-spin" />{' '}
                                Waiting for {name} to register. Run the command
                                on the machine; this checks every 3 seconds.
                            </p>
                        )}
                    </div>
                )}

                {at === 4 && (
                    <div className="flex flex-col gap-3">
                        {answered ? (
                            <Callout
                                tone={answered === 'approve' ? 'ok' : 'warn'}
                                icon={
                                    answered === 'approve'
                                        ? ThumbsUp
                                        : ThumbsDown
                                }
                                title={
                                    answered === 'approve'
                                        ? `${name} is approved`
                                        : `${name} is rejected`
                                }
                            >
                                <p>
                                    {answered === 'approve'
                                        ? 'It can take jobs now.'
                                        : 'It will not get jobs.'}
                                </p>
                                {runner && (
                                    <Button
                                        size="sm"
                                        variant="outline"
                                        className="mt-2 self-start"
                                        asChild
                                    >
                                        <Link
                                            href={flow.runners.show.url({
                                                id: runner.id,
                                            })}
                                        >
                                            <Cpu className="size-4" /> Open{' '}
                                            {runner.name}
                                        </Link>
                                    </Button>
                                )}
                            </Callout>
                        ) : (
                            <>
                                <p className="text-sm">
                                    <Hourglass className="mr-1.5 inline size-4 align-text-bottom" />{' '}
                                    {name} is{' '}
                                    <StateBadge runner state={runner?.state} />.
                                    Only approve a machine you recognise.
                                </p>
                                <div className="flex gap-2">
                                    <Button
                                        disabled={!owner || key !== 'PENDING'}
                                        title={
                                            owner
                                                ? undefined
                                                : OWNER_ONLY_REASON
                                        }
                                        onClick={() => decide('approve')}
                                    >
                                        <ThumbsUp className="size-4" /> Approve
                                    </Button>
                                    <Button
                                        variant="outline"
                                        disabled={!owner || key !== 'PENDING'}
                                        title={
                                            owner
                                                ? undefined
                                                : OWNER_ONLY_REASON
                                        }
                                        onClick={() => decide('reject')}
                                    >
                                        <ThumbsDown className="size-4" /> Reject
                                    </Button>
                                </div>
                            </>
                        )}
                    </div>
                )}

                {problem && <FieldError error={problem} />}
                <FieldError error={errors.flow} />

                <div className="flex items-center justify-between">
                    <Button
                        variant="outline"
                        disabled={
                            at === 0 || at === 4 || (at === 3 && !expired)
                        }
                        onClick={() => {
                            if (at === 3) {
                                clear();
                                setAt(1);
                            } else {
                                setAt(at - 1);
                            }
                        }}
                    >
                        <ArrowLeft className="size-4" /> Back
                    </Button>
                    {at === 1 ? (
                        <Button
                            disabled={!owner || busy || !!problem}
                            title={owner ? undefined : OWNER_ONLY_REASON}
                            onClick={make}
                        >
                            <KeyRound className="size-4" />{' '}
                            {busy
                                ? 'Making…'
                                : https
                                  ? 'Add the site'
                                  : 'Make the code'}
                        </Button>
                    ) : at === 4 ? (
                        <Button asChild variant="outline">
                            <Link href={flow.runners.index()}>
                                <Check className="size-4" /> Done
                            </Link>
                        </Button>
                    ) : (
                        <Button
                            disabled={at === 3 && (runner === null || expired)}
                            onClick={() => setAt(at + 1)}
                        >
                            Next <ArrowRight className="size-4" />
                        </Button>
                    )}
                </div>
            </div>
        </FlowShell>
    );
}
