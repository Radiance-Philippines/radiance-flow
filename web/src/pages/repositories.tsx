import { Link } from '@/components/link';
import type { ColumnDef } from '@tanstack/react-table';
import { ExternalLink, FolderGit2, Github, GitBranch, PlusCircle, RefreshCw, Settings2 } from 'lucide-react';
import { useState } from 'react';
import { DataTable } from '@/components/data-table';
import {
    Boundary,
    fAgo,
    FlowShell,
    fWhen,
    StateBadge,
    Unavailable,
    useOwner,
} from '@/components/flow/flow-ui';
import type { GithubApp, RateLimit, RepoSummary } from '@/components/flow/github-types';
import { setupOf } from '@/components/flow/github-types';
import type { Answer, Paged } from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import { Callout, EmptyState } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { router } from '@/lib/router';
import { eventName } from '@/lib/words';
import flow from '@/lib/routes';
import { cn } from '@/lib/utils';

const ERRORS: Record<string, string> = {
    expired: 'That link had expired or was already used. Press Connect GitHub to start again.',
    exists: 'A GitHub App is already connected to Flow.',
    code: 'GitHub sent back something Flow could not read. Press Connect GitHub to start again.',
    refused: 'GitHub refused to hand over the new App. Press Connect GitHub to start again.',
};

const SETUP_TONE = {
    ok: 'border-green-600/40 bg-green-600/10 text-green-800 dark:text-green-300',
    warn: 'border-amber-500/40 bg-amber-500/10 text-amber-900 dark:text-amber-300',
    idle: 'border-border bg-muted text-muted-foreground',
} as const;

export function SetupBadge({ repo }: { repo: RepoSummary }) {
    const s = setupOf(repo);

    return (
        <span
            className={cn('inline-flex w-fit items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs font-medium whitespace-nowrap', SETUP_TONE[s.tone])}
            title={s.detail}
            data-setup={s.label}
        >
            <span className="size-2 rounded-full bg-current" />
            {s.label}
        </span>
    );
}

function ConnectButton({ owner, label = 'Connect GitHub' }: { owner: boolean; label?: string }) {
    return owner ? (
        <Button asChild>
            {/* a full page visit: the server answers with the page that carries the owner to GitHub */}
            <a href="/github/app/connect">
                <Github className="size-4" /> {label}
            </a>
        </Button>
    ) : (
        <Button disabled title={OWNER_ONLY_REASON}>
            <Github className="size-4" /> {label}
        </Button>
    );
}

const credentialName = (c: string): string =>
    c.startsWith('app:') ? `Installation ${c.slice(4)}` : c === 'app-jwt' ? 'The App itself' : c === 'personal' ? 'Personal token' : c;

/** One line per credential: what GitHub said was left on its last answer, and whether Flow is holding calls back. */
export function rateLimitLine(r: RateLimit, now = Date.now()): string {
    const left = num(r.remaining);
    const held = num(r.blockedUntil) * 1000 > now;
    const base =
        left < 0
            ? 'no answer yet'
            : `${left.toLocaleString('en-US')} of ${num(r.limit).toLocaleString('en-US')} left${r.resource ? ` (${r.resource})` : ''}, resets ${fWhen(num(r.resetAt) * 1000)}`;

    return `${credentialName(r.credential)}: ${base}${held ? `; Flow is holding its calls back until ${fWhen(num(r.blockedUntil) * 1000)}` : ''}`;
}

function AppCard({ app }: { app: GithubApp }) {
    const rows: [string, string][] = [
        ['App', `${app.name ?? app.slug} (id ${app.appId})`],
        ['Organisation', app.org || '—'],
        ['Installed on', `${num(app.installations)} installation${num(app.installations) === 1 ? '' : 's'}, ${num(app.repos)} repositories`],
        ['Last delivery', num(app.lastEventAt) > 0 ? `${eventName(app.lastEvent)}, ${fAgo(app.lastEventAt)}` : 'none yet'],
        ['Webhook', app.webhookUrl ?? '—'],
    ];

    return (
        <section className="flex flex-col gap-3 rounded-xl border bg-card p-4" data-test="github-app">
            <div className="flex flex-wrap items-center gap-2">
                <span className="grid size-9 place-items-center rounded-xl bg-[#f38a35]/15 text-[#f38a35]">
                    <Github className="size-4" />
                </span>
                <h2 className="text-base font-medium">GitHub App connected</h2>
                <StateBadge state="ONLINE" />
            </div>
            <dl className="grid grid-cols-1 gap-x-4 gap-y-1 text-sm sm:grid-cols-[10rem_1fr]">
                {rows.map(([k, v]) => (
                    <div key={k} className="contents">
                        <dt className="text-muted-foreground">{k}</dt>
                        <dd className="break-words">{v}</dd>
                    </div>
                ))}
                <div className="contents" data-test="github-rate-limits">
                    <dt className="text-muted-foreground">Rate limit</dt>
                    <dd className="flex flex-col gap-0.5 break-words">
                        {(app.rateLimits ?? []).length === 0 ? (
                            <span>no call to GitHub yet</span>
                        ) : (
                            (app.rateLimits ?? []).map((r) => <span key={r.credential}>{rateLimitLine(r)}</span>)
                        )}
                    </dd>
                </div>
            </dl>
            {app.personalToken && (
                <p className="text-xs text-muted-foreground">
                    Flow is also using its personal GitHub token: repositories the App does not cover use it. Retire
                    that token once every repository is on the App.
                </p>
            )}
            <div className="flex flex-wrap gap-2">
                {app.settingsUrl && (
                    <Button size="sm" variant="outline" asChild>
                        <a href={app.settingsUrl} target="_blank" rel="noreferrer">
                            <Settings2 className="size-4" /> App settings on GitHub
                        </a>
                    </Button>
                )}
                {app.htmlUrl && (
                    <Button size="sm" variant="outline" asChild>
                        <a href={app.htmlUrl} target="_blank" rel="noreferrer">
                            <ExternalLink className="size-4" /> App page
                        </a>
                    </Button>
                )}
            </div>
        </section>
    );
}

const COLUMNS: ColumnDef<RepoSummary>[] = [
    {
        id: 'name',
        header: 'Repository',
        cell: ({ row }) => (
            <div className="flex min-w-0 flex-col">
                <span className="font-medium">{row.original.fullName}</span>
                <span className="inline-flex items-center gap-1 text-xs text-muted-foreground">
                    <GitBranch className="size-3" /> {row.original.defaultBranch || 'default branch not known yet'}
                </span>
            </div>
        ),
    },
    { id: 'setup', header: 'Setup', cell: ({ row }) => <SetupBadge repo={row.original} /> },
    {
        id: 'pipelines',
        header: 'Pipelines',
        cell: ({ row }) => {
            const files = row.original.flowFiles ?? -1;

            return files >= 0 ? `${files} file${files === 1 ? '' : 's'}, ${num(row.original.pipelines)} saved` : `${num(row.original.pipelines)} saved`;
        },
    },
    {
        id: 'run',
        header: 'Last run',
        cell: ({ row }) =>
            row.original.lastRunState ? (
                <span className="inline-flex items-center gap-2">
                    <StateBadge state={row.original.lastRunState} /> {fAgo(row.original.lastRunAt)}
                </span>
            ) : (
                '—'
            ),
    },
    {
        id: 'event',
        header: 'Last event',
        cell: ({ row }) => (num(row.original.lastEventAt) > 0 ? `${eventName(row.original.lastEvent)}, ${fAgo(row.original.lastEventAt)}` : '—'),
    },
];

/** "owner/name" → the page's address */
const open = (r: RepoSummary) => router.visit(flow.repositories.show.url({ repo: r.fullName }));

export default function FlowRepositories({
    app,
    repos,
    notice,
}: {
    app?: Answer<GithubApp>;
    repos?: Answer<Paged<RepoSummary>> | null;
    notice?: { connected: boolean; error: string };
}) {
    const owner = useOwner();
    const [busy, setBusy] = useState(false);
    const configured = !isError(app) && app?.configured === true;

    const actions = configured ? (
        <>
            {app?.installUrl &&
                (owner ? (
                    <Button asChild>
                        <a href={app.installUrl} target="_blank" rel="noreferrer">
                            <PlusCircle className="size-4" /> Install on more repositories
                        </a>
                    </Button>
                ) : (
                    <Button disabled title={OWNER_ONLY_REASON} data-test="install-more">
                        <PlusCircle className="size-4" /> Install on more repositories
                    </Button>
                ))}
            <Button
                variant="outline"
                disabled={!owner || busy}
                title={owner ? undefined : OWNER_ONLY_REASON}
                onClick={() => {
                    setBusy(true);
                    void router.post(flow.repositories.refresh.url(), {}, { onFinish: () => setBusy(false) });
                }}
            >
                <RefreshCw className={cn('size-4', busy && 'animate-spin')} /> Refresh from GitHub
            </Button>
        </>
    ) : undefined;

    return (
        <FlowShell
            title="Repositories"
            description="The GitHub repositories Flow watches: their .flow pipelines, recent runs and pull request checks."
            ownerWhat="connect GitHub or refresh the repositories"
            actions={actions}
        >
            {notice?.connected && (
                <Callout tone="ok" title="GitHub App created">
                    <p>Now install it: press Install on more repositories and pick the repositories Flow should watch.</p>
                </Callout>
            )}
            {notice?.error && ERRORS[notice.error] && (
                <Callout tone="error" title="GitHub was not connected">
                    <p>{ERRORS[notice.error]}</p>
                </Callout>
            )}
            <Boundary data={app}>
                {(a) =>
                    a.configured ? (
                        <>
                            <AppCard app={a} />
                            {isError(repos) ? (
                                <Unavailable answer={repos} />
                            ) : (
                                <DataTable
                                    page={repos ?? undefined}
                                    only={['repos']}
                                    columns={COLUMNS}
                                    getRowId={(r) => r.fullName}
                                    searchPlaceholder="Search repositories…"
                                    noun={['repository', 'repositories']}
                                    onRowClick={open}
                                    cardsBelow={900}
                                    empty={
                                        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                                            <FolderGit2 className="size-8" />
                                            <p className="font-medium text-foreground">The App is not installed on any repository yet</p>
                                            <p>Press Install on more repositories, pick the repositories, then Refresh from GitHub.</p>
                                        </div>
                                    }
                                    renderCard={(r) => (
                                        <Link
                                            href={flow.repositories.show.url({ repo: r.fullName })}
                                            className="flex flex-col gap-2 rounded-xl border bg-card p-3 text-sm"
                                        >
                                            <span className="font-medium break-words">{r.fullName}</span>
                                            <SetupBadge repo={r} />
                                            <span className="text-xs text-muted-foreground">
                                                {num(r.pipelines)} saved pipelines
                                                {r.lastRunState ? ` · last run ${fAgo(r.lastRunAt)}` : ''}
                                                {num(r.lastEventAt) > 0 ? ` · last event ${eventName(r.lastEvent)}, ${fAgo(r.lastEventAt)}` : ''}
                                            </span>
                                        </Link>
                                    )}
                                />
                            )}
                        </>
                    ) : (
                        <EmptyState
                            icon={Github}
                            title="Connect GitHub"
                            className="w-full"
                            action={<ConnectButton owner={owner} />}
                        >
                            <p>
                                Flow creates its own GitHub App in {a.org || 'your organisation'} with one click, then you
                                pick the repositories. Flow then gets short-lived tokens, webhooks without setup, and a check
                                on every pull request. Nothing is installed until you choose repositories.
                            </p>
                            {!owner && <p className="mt-1">Only the owner can connect GitHub.</p>}
                        </EmptyState>
                    )
                }
            </Boundary>
        </FlowShell>
    );
}
