import { Link } from '@/components/link';
import { useState } from 'react';
import { ArrowLeft, CheckCircle2, ChevronDown, ChevronUp, CircleDashed, ExternalLink, FileCode2, GitBranch, GitPullRequest, History, LayoutList, Loader2, PlayCircle, ShieldCheck, XCircle } from 'lucide-react';
import { PagedList } from '@/components/flow/paged-list';
import {
    Boundary,
    fAgo,
    FlowShell,
    StateBadge,
} from '@/components/flow/flow-ui';
import type { RepoDetail, RepoPipeline, RepoPull, RepoRun } from '@/components/flow/github-types';
import { setupOf } from '@/components/flow/github-types';
import type { Answer } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { type CoverageAnswer, type FindingsAnswer, PullQuality, QualityTab } from '@/components/flow/quality';
import type { QualityRepo } from '@/components/flow/quality-types';
import { Callout } from '@/components/network-ui';
import { Pills } from '@/components/pills';
import { router } from '@/lib/router';
import { eventName } from '@/lib/words';
import { Button } from '@/components/ui/button';
import { SetupBadge } from '@/pages/repositories';
import flow from '@/lib/routes';

const CHECK = {
    passed: { icon: CheckCircle2, label: 'Checks passed', tone: 'text-green-700 dark:text-green-400' },
    failed: { icon: XCircle, label: 'Checks failed', tone: 'text-red-700 dark:text-red-400' },
    running: { icon: Loader2, label: 'Checks running', tone: 'text-sky-700 dark:text-sky-400' },
    none: { icon: CircleDashed, label: 'No Flow run', tone: 'text-muted-foreground' },
} as const;

function CheckState({ state }: { state?: string }) {
    const c = CHECK[(state as keyof typeof CHECK) in CHECK ? (state as keyof typeof CHECK) : 'none'];
    const Icon = c.icon;

    return (
        <span className={`inline-flex items-center gap-1.5 text-sm font-medium ${c.tone}`} data-check={state}>
            <Icon className={state === 'running' ? 'size-4 animate-spin' : 'size-4'} /> {c.label}
        </span>
    );
}

function Section({ icon: Icon, title, children }: { icon: typeof History; title: string; children: React.ReactNode }) {
    return (
        <section className="flex flex-col gap-3 rounded-xl border bg-card p-4">
            <h2 className="flex items-center gap-2 text-base font-medium">
                <Icon className="size-4 text-muted-foreground" /> {title}
            </h2>
            {children}
        </section>
    );
}

const CARD = 'rounded-lg border bg-background';

function OpenRun({ id }: { id: string }) {
    return (
        <Button size="sm" variant="outline" asChild>
            <Link href={flow.pipelines.runs.show.url({ id })} data-test="open-run">
                <PlayCircle className="size-4" /> Open run
            </Link>
        </Button>
    );
}

function Runs({ runs }: { runs: RepoRun[] }) {
    return (
        <PagedList
            rows={runs}
            prefix="runs_"
            noun={['run', 'runs']}
            getRowId={(r) => r.id}
            renderCard={(r) => (
                <div className={`${CARD} flex flex-wrap items-center gap-x-3 gap-y-2 p-3 text-sm`}>
                    <span className="font-medium">
                        {r.pipeline} #{num(r.number)}
                    </span>
                    <StateBadge state={r.state} />
                    <span className="font-mono text-xs text-muted-foreground">{(r.sha ?? '').slice(0, 7)}</span>
                    <span className="text-xs text-muted-foreground">{fAgo(r.createdAt)}</span>
                    <span className="ml-auto">
                        <OpenRun id={r.id} />
                    </span>
                </div>
            )}
        />
    );
}

function Pipelines({ pipelines }: { pipelines: RepoPipeline[] }) {
    return (
        <PagedList
            rows={pipelines}
            prefix="pipes_"
            noun={['pipeline', 'pipelines']}
            getRowId={(p) => p.name}
            renderCard={(p) => (
                <Link href={flow.pipelines.show.url({ name: p.name })} className={`${CARD} flex flex-wrap items-center gap-x-3 gap-y-1 p-3 text-sm hover:bg-muted/50`}>
                    <FileCode2 className="size-4 text-muted-foreground" />
                    <span className="font-medium">{p.name}</span>
                    <span className="font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]">{p.path}</span>
                    <span className="ml-auto text-xs text-muted-foreground">
                        {(p.sha ?? '').slice(0, 7)} · {fAgo(p.updatedAt)}
                    </span>
                </Link>
            )}
        />
    );
}

function Pull({ p, repo }: { p: RepoPull; repo: string }) {
    const [open, setOpen] = useState(false);

    return (
        <div className={`${CARD} flex flex-wrap items-center gap-x-3 gap-y-2 p-3 text-sm`} data-test={`pull-${p.number}`}>
            <GitPullRequest className="size-4 text-muted-foreground" />
            <a className="font-medium hover:underline" href={p.url} target="_blank" rel="noreferrer">
                #{num(p.number)} {p.title}
            </a>
            <span className="text-xs text-muted-foreground">{p.author}</span>
            <span className="ml-auto flex flex-wrap items-center gap-3">
                <CheckState state={p.checkState} />
                {(p.runs ?? [])[0] && <OpenRun id={(p.runs ?? [])[0].id} />}
                <Button size="sm" variant="outline" aria-expanded={open} onClick={() => setOpen(!open)} data-test={`pull-quality-toggle-${p.number}`}>
                    <ShieldCheck className="size-4" /> Code quality {open ? <ChevronUp className="size-4" /> : <ChevronDown className="size-4" />}
                </Button>
            </span>
            {open && (
                <div className="basis-full">
                    <PullQuality repo={repo} number={p.number} />
                </div>
            )}
        </div>
    );
}

export default function FlowRepository({
    name,
    detail,
    tab = 'overview',
    quality,
    findings,
    coverage,
    filters = { tool: null, severity: null, state: 'open' },
}: {
    name: string;
    detail?: Answer<RepoDetail>;
    tab?: 'overview' | 'quality';
    quality?: Answer<QualityRepo> | null;
    findings?: FindingsAnswer | null;
    coverage?: CoverageAnswer | null;
    filters?: { tool: string | null; severity: string | null; state: string };
}) {
    return (
        <FlowShell
            title={name}
            description="Pipelines in .flow, the latest runs and the open pull requests with their checks."
            ownerWhat={tab === 'quality' ? 'change the quality settings' : undefined}
            waiting={tab === 'quality' && quality === undefined}
            actions={
                <Button variant="outline" asChild>
                    <Link href={flow.repositories.index()}>
                        <ArrowLeft className="size-4" /> All repositories
                    </Link>
                </Button>
            }
        >
            <Pills
                id="flow-repo-tab"
                label="Repository sections"
                value={tab}
                onChange={(v) => router.get(flow.repositories.show.url({ repo: name, query: { tab: v === 'quality' ? 'quality' : null } }))}
                items={[
                    { value: 'overview', title: 'Overview', icon: LayoutList },
                    { value: 'quality', title: 'Code quality', icon: ShieldCheck },
                ]}
            />
            {tab === 'quality' && <QualityTab name={name} quality={quality} findings={findings} coverage={coverage} filters={filters} />}
            {tab === 'overview' && (
            <Boundary data={detail}>
                {(d) => {
                    const setup = setupOf(d.repo);

                    return (
                        <>
                            <section className="flex flex-wrap items-center gap-3 rounded-xl border bg-card p-4 text-sm" data-test="repo-setup">
                                <SetupBadge repo={d.repo} />
                                <span className="text-muted-foreground">{setup.detail}</span>
                                <span className="inline-flex items-center gap-1 text-muted-foreground">
                                    <GitBranch className="size-3.5" /> {d.repo.defaultBranch || 'default branch not known yet'}
                                </span>
                                <span className="text-muted-foreground">
                                    Last event: {num(d.repo.lastEventAt) > 0 ? `${eventName(d.repo.lastEvent)}, ${fAgo(d.repo.lastEventAt)}` : 'none yet'}
                                </span>
                                {d.htmlUrl && (
                                    <Button size="sm" variant="outline" className="ml-auto" asChild>
                                        <a href={d.htmlUrl} target="_blank" rel="noreferrer">
                                            <ExternalLink className="size-4" /> Open on GitHub
                                        </a>
                                    </Button>
                                )}
                            </section>
                            {d.flowError && (
                                <Callout tone="warn" title="Could not read the .flow folder">
                                    <p>{d.flowError}</p>
                                </Callout>
                            )}
                            <Section icon={FileCode2} title="Pipelines in .flow">
                                {(d.pipelines ?? []).length === 0 ? (
                                    <p className="text-sm text-muted-foreground">
                                        No .flow folder yet: add .flow/*.yml to the default branch, push, and the pipelines show here.
                                    </p>
                                ) : (
                                    <Pipelines pipelines={d.pipelines ?? []} />
                                )}
                            </Section>
                            <Section icon={History} title="Last runs on the default branch">
                                {(d.runs ?? []).length === 0 ? (
                                    <p className="text-sm text-muted-foreground">No runs yet. A push to the default branch starts one.</p>
                                ) : (
                                    <Runs runs={d.runs ?? []} />
                                )}
                            </Section>
                            <Section icon={GitPullRequest} title="Open pull requests">
                                {d.pullsError ? (
                                    <Callout tone="warn" title="Could not read the pull requests">
                                        <p>{d.pullsError}</p>
                                    </Callout>
                                ) : (d.pulls ?? []).length === 0 ? (
                                    <p className="text-sm text-muted-foreground">No open pull requests.</p>
                                ) : (
                                    <PagedList
                                        rows={d.pulls ?? []}
                                        prefix="pulls_"
                                        noun={['pull request', 'pull requests']}
                                        getRowId={(p) => String(p.number)}
                                        renderCard={(p) => <Pull p={p} repo={name} />}
                                    />
                                )}
                            </Section>
                        </>
                    );
                }}
            </Boundary>
            )}
        </FlowShell>
    );
}
