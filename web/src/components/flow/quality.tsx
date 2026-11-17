import type { ColumnDef } from '@tanstack/react-table';
import {
    ActivitySquare,
    AlertTriangle,
    Bug,
    CheckCircle2,
    FileSearch,
    FlaskConical,
    Gauge,
    ListFilter,
    RefreshCw,
    Save,
    ShieldAlert,
    ShieldCheck,
    SlidersHorizontal,
    TrendingUp,
    XCircle,
} from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { LineChart } from '@/components/chart';
import { DataTable, visitList } from '@/components/data-table';
import { Boundary, fAgo, useOwner } from '@/components/flow/flow-ui';
import { PagedList } from '@/components/flow/paged-list';
import type {
    FileCoverage,
    FindingRow,
    QualityFinding,
    QualityPull,
    QualityRepo,
    QualitySummary,
} from '@/components/flow/quality-types';
import { pct, SEVERITIES } from '@/components/flow/quality-types';
import type { Answer, Paged } from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import { Callout, Field } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Skeleton } from '@/components/ui/skeleton';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { api, plain } from '@/lib/api';
import { router } from '@/lib/router';
import flow from '@/lib/routes';

const SEVERITY_TONE: Record<string, string> = {
    critical: 'border-red-700/40 bg-red-700/10 text-red-800 dark:text-red-300',
    high: 'border-red-600/40 bg-red-600/10 text-red-800 dark:text-red-300',
    error: 'border-red-600/40 bg-red-600/10 text-red-800 dark:text-red-300',
    medium: 'border-amber-500/40 bg-amber-500/10 text-amber-900 dark:text-amber-300',
    warning: 'border-amber-500/40 bg-amber-500/10 text-amber-900 dark:text-amber-300',
    low: 'border-sky-500/40 bg-sky-500/10 text-sky-800 dark:text-sky-300',
    note: 'border-border bg-muted text-muted-foreground',
    info: 'border-border bg-muted text-muted-foreground',
};

export function SeverityBadge({ severity }: { severity?: string }) {
    const s = severity ?? 'info';

    return (
        <span
            className={`inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium capitalize ${SEVERITY_TONE[s] ?? SEVERITY_TONE.info}`}
            data-severity={s}
        >
            {s}
        </span>
    );
}

function Verdict({ s }: { s?: QualitySummary }) {
    if (!s || s.verdict === 'none' || !s.verdict) {
        return (
            <span className="inline-flex items-center gap-1.5 text-sm font-medium text-muted-foreground" data-verdict="none">
                <ActivitySquare className="size-4" /> No results yet
            </span>
        );
    }

    const ok = s.verdict === 'passed';

    return (
        <span
            className={`inline-flex items-center gap-1.5 text-sm font-medium ${ok ? 'text-green-700 dark:text-green-400' : 'text-red-700 dark:text-red-400'}`}
            data-verdict={s.verdict}
        >
            {ok ? <CheckCircle2 className="size-4" /> : <XCircle className="size-4" />}
            {ok ? 'Quality gate passed' : 'Quality gate failed'}
        </span>
    );
}

function Tile({ icon: Icon, label, value, detail, tone }: { icon: typeof Bug; label: string; value: string; detail?: string; tone?: string }) {
    return (
        <div className="flex min-w-0 flex-col gap-1 rounded-xl border bg-card p-3" data-test={`tile-${label.toLowerCase().replace(/\W+/g, '-')}`}>
            <span className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <Icon className="size-3.5" /> {label}
            </span>
            <span className={`text-xl font-semibold tabular-nums ${tone ?? ''}`}>{value}</span>
            {detail && <span className="text-xs text-muted-foreground">{detail}</span>}
        </div>
    );
}

/** The numbers of one run or commit: tests, coverage, lint, findings by severity */
export function Tiles({ s }: { s: QualitySummary }) {
    const sev = SEVERITIES.map((k) => [k, num(s[k])] as const);
    const worst = sev.find(([, n]) => n > 0);

    return (
        <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
            <Tile
                icon={FlaskConical}
                label="Tests"
                value={s.hasTests ? `${num(s.testsPassed)} passed` : '–'}
                detail={s.hasTests ? `${num(s.testsFailed)} failed, ${num(s.testsSkipped)} skipped` : 'Not reported'}
                tone={num(s.testsFailed) > 0 ? 'text-red-700 dark:text-red-400' : undefined}
            />
            <Tile
                icon={Gauge}
                label="Coverage"
                value={s.hasCoverage ? pct(s.linesPct) : '–'}
                detail={s.hasCoverage ? `branches ${pct(s.branchesPct)}${(s.diffPct ?? 0) >= 0 ? `, diff ${pct(s.diffPct)}` : ''}` : 'Not reported'}
            />
            <Tile
                icon={AlertTriangle}
                label="Lint and types"
                value={s.hasLint ? `${num(s.lintErrors)} errors` : '–'}
                detail={s.hasLint ? `${num(s.lintWarnings)} warnings` : 'Not reported'}
                tone={num(s.lintErrors) > 0 ? 'text-red-700 dark:text-red-400' : undefined}
            />
            <Tile
                icon={ShieldAlert}
                label="Security findings"
                value={s.hasSecurity ? String(sev.reduce((a, [, n]) => a + n, 0)) : '–'}
                detail={s.hasSecurity ? (worst ? sev.filter(([, n]) => n > 0).map(([k, n]) => `${n} ${k}`).join(', ') : 'None found') : 'Not reported'}
                tone={worst && (worst[0] === 'critical' || worst[0] === 'high') ? 'text-red-700 dark:text-red-400' : undefined}
            />
        </div>
    );
}

function Section({ icon: Icon, title, children, aside }: { icon: typeof Bug; title: string; children: React.ReactNode; aside?: React.ReactNode }) {
    return (
        <section className="flex flex-col gap-3 rounded-xl border bg-card p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
                <h2 className="flex items-center gap-2 text-base font-medium">
                    <Icon className="size-4 text-muted-foreground" /> {title}
                </h2>
                {aside}
            </div>
            {children}
        </section>
    );
}

/* -------------------------------------------------------------------------------------------- trends */

const WEEK = 7 * 86400;

function Trends({ trend }: { trend: QualitySummary[] }) {
    const t = trend.map((p) => num(p.at) / 1000);
    const val = (has: (p: QualitySummary) => boolean, v: (p: QualitySummary) => number) => trend.map((p) => (has(p) ? v(p) : null));

    return (
        <div className="grid gap-5 md:grid-cols-2" data-test="quality-trends">
            <LineChart
                title="Tests"
                t={t}
                span={WEEK}
                format={(v) => String(Math.round(v))}
                series={[
                    { name: 'passed', color: '#66bb6a', values: val((p) => !!p.hasTests, (p) => num(p.testsPassed)) },
                    { name: 'failed', color: '#ef5350', values: val((p) => !!p.hasTests, (p) => num(p.testsFailed)) },
                ]}
            />
            <LineChart
                title="Coverage"
                t={t}
                span={WEEK}
                max={100}
                format={(v) => `${Math.round(v)}%`}
                series={[
                    { name: 'lines', color: '#4fc3f7', values: val((p) => !!p.hasCoverage, (p) => p.linesPct ?? 0) },
                    { name: 'branches', color: '#b388ff', values: val((p) => !!p.hasCoverage && (p.branchesPct ?? 0) >= 0, (p) => p.branchesPct ?? 0) },
                ]}
            />
            <LineChart
                title="Lint and type warnings"
                t={t}
                span={WEEK}
                format={(v) => String(Math.round(v))}
                series={[
                    { name: 'errors', color: '#ef5350', values: val((p) => !!p.hasLint, (p) => num(p.lintErrors)) },
                    { name: 'warnings', color: '#ffd54a', values: val((p) => !!p.hasLint, (p) => num(p.lintWarnings)) },
                ]}
            />
            <LineChart
                title="Security findings"
                t={t}
                span={WEEK}
                format={(v) => String(Math.round(v))}
                series={[
                    { name: 'critical + high', color: '#ef5350', values: val((p) => !!p.hasSecurity, (p) => num(p.critical) + num(p.high)) },
                    { name: 'medium', color: '#f38a35', values: val((p) => !!p.hasSecurity, (p) => num(p.medium)) },
                    { name: 'low + info', color: '#4fc3f7', values: val((p) => !!p.hasSecurity, (p) => num(p.low) + num(p.info)) },
                ]}
            />
        </div>
    );
}

/* ------------------------------------------------------------------------------------------- settings */

const GATES = [
    { value: 'critical', label: 'Critical' },
    { value: 'high', label: 'High (default)' },
    { value: 'medium', label: 'Medium' },
    { value: 'low', label: 'Low' },
    { value: 'none', label: 'Never fail on findings' },
];

function SettingsForm({ name, settings }: { name: string; settings?: QualityRepo['settings'] }) {
    const owner = useOwner();
    const [sev, setSev] = useState(settings?.failSeverity || 'high');
    const [min, setMin] = useState(settings?.minCoverage !== undefined && settings.minCoverage >= 0 ? String(settings.minCoverage) : '');
    const [busy, setBusy] = useState(false);
    const [errors, setErrors] = useState<Record<string, string>>({});
    const n = min.trim() === '' ? -1 : Number(min);
    const bad = min.trim() !== '' && (!Number.isFinite(n) || n < 0 || n > 100) ? 'A number from 0 to 100, or empty for no threshold.' : null;

    return (
        <form
            className="flex flex-col gap-4"
            data-test="quality-settings"
            onSubmit={(e) => {
                e.preventDefault();

                if (bad) {
                    setErrors({ minCoverage: bad });

                    return;
                }

                void router.post(
                    flow.quality.settings.url(),
                    { fullName: name, failSeverity: sev, minCoverage: n },
                    { preserveScroll: true, onStart: () => setBusy(true), onFinish: () => setBusy(false), onError: setErrors },
                );
            }}
        >
            <div className="grid gap-4 sm:grid-cols-2">
                <Field label="Fail the check on findings at or above" htmlFor="q-sev">
                    <Select value={sev} onValueChange={setSev} disabled={!owner}>
                        <SelectTrigger id="q-sev" className="w-full" title={owner ? undefined : OWNER_ONLY_REASON}>
                            <ShieldAlert className="size-4" />
                            <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                            {GATES.map((g) => (
                                <SelectItem key={g.value} value={g.value}>
                                    {g.label}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                </Field>
                <Field label="Fail below this line coverage (%)" htmlFor="q-min" hint="Leave empty for no threshold." error={errors.minCoverage}>
                    <Input
                        id="q-min"
                        inputMode="decimal"
                        placeholder="No threshold"
                        value={min}
                        disabled={!owner}
                        title={owner ? undefined : OWNER_ONLY_REASON}
                        onChange={(e) => setMin(e.target.value)}
                    />
                </Field>
            </div>
            <p className="text-xs text-muted-foreground">
                A failing test always fails the check too. Lint results never do on their own.
            </p>
            {errors.flow && (
                <Callout tone="error" title="Could not save">
                    <p>{errors.flow}</p>
                </Callout>
            )}
            <div>
                <Button type="submit" disabled={!owner || busy} title={owner ? undefined : OWNER_ONLY_REASON}>
                    <Save className="size-4" /> {busy ? 'Saving…' : 'Save quality settings'}
                </Button>
            </div>
        </form>
    );
}

/* -------------------------------------------------------------------------------------------- tables */

const FINDING_COLUMNS: ColumnDef<FindingRow>[] = [
    { id: 'severity', header: 'Severity', cell: ({ row: { original: r } }) => <SeverityBadge severity={r.finding?.severity} /> },
    { id: 'tool', header: 'Tool', cell: ({ row: { original: r } }) => <span className="text-sm">{r.finding?.tool}</span> },
    {
        id: 'rule',
        header: 'Rule',
        cell: ({ row: { original: r } }) => <span className="font-mono text-xs break-all whitespace-normal">{r.finding?.rule}</span>,
    },
    {
        id: 'where',
        header: 'Location',
        cell: ({ row: { original: r } }) => (
            <span className="font-mono text-xs break-all whitespace-normal">
                {r.finding?.path}
                {num(r.finding?.line) > 0 ? `:${num(r.finding?.line)}` : ''}
            </span>
        ),
    },
    {
        id: 'message',
        header: 'What',
        cell: ({ row: { original: r } }) => <span className="line-clamp-2 block text-sm break-words whitespace-normal text-muted-foreground">{r.finding?.message}</span>,
    },
    {
        id: 'state',
        header: 'State',
        cell: ({ row: { original: r } }) => (
            <span className={`text-xs font-medium ${r.state === 'fixed' ? 'text-green-700 dark:text-green-400' : 'text-muted-foreground'}`}>{r.state === 'fixed' ? 'Fixed' : 'Open'}</span>
        ),
    },
];

export type FindingsAnswer = Answer<Paged<FindingRow> & { tools?: string[] }>;

function Findings({ findings, tool, severity, state }: { findings: FindingsAnswer | null | undefined; tool: string | null; severity: string | null; state: string }) {
    const tools = findings && !isError(findings) ? (findings.tools ?? []) : [];
    const filtered = tool !== null || severity !== null || state !== 'open';

    if (isError(findings)) {
        return (
            <Callout tone="warn" title="Could not read the findings">
                <p>{findings.error}</p>
            </Callout>
        );
    }

    return (
        <DataTable
            page={findings ?? undefined}
            only={['findings']}
            columns={FINDING_COLUMNS}
            getRowId={(r) => `${r.finding?.fingerprint}-${r.state}-${r.sha}`}
            search={false}
            noun={['finding', 'findings']}
            filtersActive={filtered}
            onClearFilters={(reset) => visitList({ ...reset, f_tool: null, f_severity: null, f_state: null }, { only: ['findings', 'tab'] })}
            testid="quality-findings"
            cardsBelow={900}
            toolbar={
                <div className="flex flex-wrap gap-2">
                    <Select value={tool ?? 'all'} onValueChange={(v) => visitList({ f_tool: v === 'all' ? null : v, f_page: null }, { only: ['findings', 'tab'] })}>
                        <SelectTrigger className="w-full sm:w-44" aria-label="Tool">
                            <Bug className="size-4" />
                            <SelectValue placeholder="All tools" />
                        </SelectTrigger>
                        <SelectContent>
                            <SelectItem value="all">All tools</SelectItem>
                            {(tool && !tools.includes(tool) ? [...tools, tool] : tools).map((t) => (
                                <SelectItem key={t} value={t}>
                                    {t}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                    <Select value={severity ?? 'all'} onValueChange={(v) => visitList({ f_severity: v === 'all' ? null : v, f_page: null }, { only: ['findings', 'tab'] })}>
                        <SelectTrigger className="w-full sm:w-44" aria-label="Severity">
                            <ShieldAlert className="size-4" />
                            <SelectValue placeholder="All severities" />
                        </SelectTrigger>
                        <SelectContent>
                            <SelectItem value="all">All severities</SelectItem>
                            {[...SEVERITIES, 'error', 'warning', 'note'].map((s) => (
                                <SelectItem key={s} value={s} className="capitalize">
                                    {s}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                    <Select value={state} onValueChange={(v) => visitList({ f_state: v === 'open' ? null : v, f_page: null }, { only: ['findings', 'tab'] })}>
                        <SelectTrigger className="w-full sm:w-40" aria-label="State">
                            <ListFilter className="size-4" />
                            <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                            <SelectItem value="open">Open</SelectItem>
                            <SelectItem value="fixed">Fixed</SelectItem>
                            <SelectItem value="all">All</SelectItem>
                        </SelectContent>
                    </Select>
                </div>
            }
            empty={
                <div className="flex flex-col items-center gap-2 px-4 py-10 text-center text-sm text-muted-foreground">
                    <ShieldCheck className="size-8 text-green-600" />
                    <p className="font-medium text-foreground">{state === 'fixed' ? 'Nothing fixed since the last commit' : 'No open findings'}</p>
                    <p>Findings from gitleaks, osv-scanner, Opengrep and imported SARIF files show here.</p>
                </div>
            }
            renderCard={(r) => (
                <div className="flex flex-col gap-1.5 rounded-xl border bg-card p-3 text-sm">
                    <div className="flex items-center gap-2">
                        <SeverityBadge severity={r.finding?.severity} />
                        <span className="text-xs text-muted-foreground">{r.finding?.tool}</span>
                        <span className="ml-auto text-xs">{r.state === 'fixed' ? 'Fixed' : 'Open'}</span>
                    </div>
                    <span className="font-mono text-xs break-all">
                        {r.finding?.path}
                        {num(r.finding?.line) > 0 ? `:${num(r.finding?.line)}` : ''}
                    </span>
                    <span className="text-muted-foreground">{r.finding?.message}</span>
                </div>
            )}
        />
    );
}

function CoverageBar({ hit, total }: { hit: number; total: number }) {
    const p = total > 0 ? (hit * 100) / total : 100;

    return (
        <span className="flex items-center gap-2">
            <span className="h-2 w-20 overflow-hidden rounded-full bg-muted" aria-hidden>
                <span className={`block h-full rounded-full ${p >= 80 ? 'bg-green-600' : p >= 50 ? 'bg-amber-500' : 'bg-red-600'}`} style={{ width: `${p}%` }} />
            </span>
            <span className="tabular-nums">{total > 0 ? `${p.toFixed(1)}%` : '–'}</span>
        </span>
    );
}

const COVERAGE_COLUMNS: ColumnDef<FileCoverage>[] = [
    {
        id: 'path',
        header: 'File',
        accessorFn: (r) => r.path,
        enableSorting: true,
        cell: ({ row: { original: r } }) => <span className="font-mono text-xs break-all whitespace-normal">{r.path}</span>,
    },
    {
        id: 'lines',
        header: 'Lines',
        accessorFn: (r) => num(r.linesHit) / Math.max(1, num(r.linesTotal)),
        enableSorting: true,
        cell: ({ row: { original: r } }) => <CoverageBar hit={num(r.linesHit)} total={num(r.linesTotal)} />,
    },
    {
        id: 'covered',
        header: 'Covered',
        cell: ({ row: { original: r } }) => (
            <span className="text-xs text-muted-foreground tabular-nums">
                {num(r.linesHit)} / {num(r.linesTotal)}
            </span>
        ),
    },
    {
        id: 'branches',
        header: 'Branches',
        accessorFn: (r) => num(r.branchesHit) / Math.max(1, num(r.branchesTotal)),
        enableSorting: true,
        cell: ({ row: { original: r } }) => <CoverageBar hit={num(r.branchesHit)} total={num(r.branchesTotal)} />,
    },
];

export type CoverageAnswer = Answer<Paged<FileCoverage>>;

function Coverage({ coverage }: { coverage: CoverageAnswer | null | undefined }) {
    if (isError(coverage)) {
        return (
            <Callout tone="warn" title="Could not read the coverage">
                <p>{coverage.error}</p>
            </Callout>
        );
    }

    return (
        <DataTable
            page={coverage ?? undefined}
            only={['coverage']}
            columns={COVERAGE_COLUMNS}
            getRowId={(r) => r.path}
            search={false}
            noun={['file', 'files']}
            testid="quality-coverage"
            empty={
                <div className="flex flex-col items-center gap-2 px-4 py-10 text-center text-sm text-muted-foreground">
                    <FileSearch className="size-8" />
                    <p className="font-medium text-foreground">No coverage yet</p>
                    <p>Add a coverage step (lcov, Cobertura, Clover or llvm-cov) to a pipeline that runs on the default branch.</p>
                </div>
            }
            renderCard={(r) => (
                <div className="flex flex-col gap-1.5 rounded-xl border bg-card p-3 text-sm">
                    <span className="font-mono text-xs break-all">{r.path}</span>
                    <CoverageBar hit={num(r.linesHit)} total={num(r.linesTotal)} />
                </div>
            )}
        />
    );
}

/* ---------------------------------------------------------------------------------------------- the tab */

export function QualityTab({
    name,
    quality,
    findings,
    coverage,
    filters,
}: {
    name: string;
    quality?: Answer<QualityRepo> | null;
    findings?: FindingsAnswer | null;
    coverage?: CoverageAnswer | null;
    filters: { tool: string | null; severity: string | null; state: string };
}) {
    return (
        <div className="flex flex-col gap-5" data-test="quality-tab">
            <Boundary data={quality ?? undefined}>
                {(q) => {
                    const l = q.latest;

                    return (
                        <>
                            <section className="flex flex-col gap-3 rounded-xl border bg-card p-4" data-test="quality-status">
                                <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-sm">
                                    <Verdict s={l} />
                                    {l && l.verdict !== 'none' && (
                                        <span className="text-muted-foreground">
                                            {q.defaultBranch || 'default branch'} at <span className="font-mono">{(l.sha ?? '').slice(0, 7)}</span>, {fAgo(l.at)}
                                        </span>
                                    )}
                                </div>
                                {l?.verdictReason && <p className="text-sm text-red-700 dark:text-red-400">{l.verdictReason}.</p>}
                                {l && num(l.dropped) > 0 && (
                                    <p className="text-xs text-muted-foreground">{num(l.dropped)} more findings did not fit in the step’s report.</p>
                                )}
                                {l ? (
                                    <Tiles s={l} />
                                ) : (
                                    <div className="flex flex-col items-center gap-2 px-4 py-8 text-center text-sm text-muted-foreground" data-test="quality-empty">
                                        <ActivitySquare className="size-8" />
                                        <p className="font-medium text-foreground">No quality results on the default branch yet</p>
                                        <p>
                                            Add the steps test-report, coverage, scan-secrets, scan-deps or sast to a pipeline that runs when you push to {q.defaultBranch || 'the default branch'}.
                                        </p>
                                    </div>
                                )}
                            </section>
                            {(q.trend ?? []).length > 0 && (
                                <Section icon={TrendingUp} title="Trends over the last commits">
                                    <Trends trend={q.trend ?? []} />
                                </Section>
                            )}
                            <Section icon={SlidersHorizontal} title="Quality settings">
                                <SettingsForm key={`${q.settings?.failSeverity}-${q.settings?.minCoverage}`} name={name} settings={q.settings} />
                            </Section>
                        </>
                    );
                }}
            </Boundary>
            <Section icon={ShieldAlert} title="Findings">
                <Findings findings={findings} {...filters} />
            </Section>
            <Section icon={Gauge} title="Coverage per file">
                <Coverage coverage={coverage} />
            </Section>
        </div>
    );
}

/* ---------------------------------------------------------------------------------- pull request panel */

type PanelState = { phase: 'loading' } | { phase: 'error'; message: string } | { phase: 'done'; data: QualityPull };

/** The quality of one pull request: its numbers, diff coverage, the findings the default branch does not have. */
export function PullQuality({ repo, number }: { repo: string; number: string }) {
    const [state, setState] = useState<PanelState>({ phase: 'loading' });
    const [slow, setSlow] = useState(false);
    const load = useCallback(() => {
        setState({ phase: 'loading' });
        api<QualityPull>('Quality/GetPull', { fullName: repo, number })
            .then((data) => setState({ phase: 'done', data }))
            .catch((e) => setState({ phase: 'error', message: plain(e) }));
    }, [repo, number]);

    useEffect(load, [load]);
    useEffect(() => {
        if (state.phase !== 'loading') {
            setSlow(false);

            return;
        }

        const t = setTimeout(() => setSlow(true), 4000);

        return () => clearTimeout(t);
    }, [state.phase]);

    return (
        <div className="flex flex-col gap-3 rounded-xl border bg-muted/30 p-3" data-test={`pull-quality-${number}`}>
            {state.phase === 'loading' && (
                <div className="flex flex-col gap-2" aria-busy="true">
                    <Skeleton className="h-5 w-48 rounded-lg" />
                    <Skeleton className="h-16 w-full rounded-xl" />
                    {slow && <p className="text-xs text-muted-foreground">Flow is slow to answer…</p>}
                </div>
            )}
            {state.phase === 'error' && (
                <Callout tone="warn" title="Could not read the quality of this pull request">
                    <p>{state.message}</p>
                    <div>
                        <Button size="sm" variant="outline" onClick={load}>
                            <RefreshCw className="size-4" /> Try again
                        </Button>
                    </div>
                </Callout>
            )}
            {state.phase === 'done' && <PullBody d={state.data} number={number} />}
        </div>
    );
}

function PullBody({ d, number }: { d: QualityPull; number: string }) {
    const l = d.latest;

    if (!l || l.verdict === 'none') {
        return (
            <p className="flex items-center gap-2 text-sm text-muted-foreground" data-test="pull-quality-empty">
                <ActivitySquare className="size-4" /> No quality results for this pull request yet. They appear when its pipeline has run a quality step.
            </p>
        );
    }

    const diff = l.hasCoverage ? (l.diffPct ?? 0) : -1;
    const total = num(d.newTotal);

    return (
        <>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-sm">
                <Verdict s={l} />
                <span className="text-muted-foreground">
                    commit <span className="font-mono">{(l.sha ?? '').slice(0, 7)}</span>, {fAgo(l.at)}
                </span>
                {l.hasCoverage && (
                    <span className="font-medium" data-test="diff-coverage">
                        Diff coverage {diff >= 0 ? pct(diff) : 'not known'}
                    </span>
                )}
            </div>
            {l.verdictReason && <p className="text-sm text-red-700 dark:text-red-400">{l.verdictReason}.</p>}
            <Tiles s={l} />
            <div className="flex flex-col gap-2">
                <h3 className="flex items-center gap-2 text-sm font-medium">
                    <ShieldAlert className="size-4 text-muted-foreground" /> New findings ({total})
                </h3>
                {(d.newFindings ?? []).length === 0 ? (
                    <p className="text-sm text-muted-foreground">No finding that the default branch does not already have.</p>
                ) : (
                    <PagedList
                        rows={d.newFindings ?? []}
                        prefix={`pq${number}_`}
                        noun={['new finding', 'new findings']}
                        getRowId={(f: QualityFinding) => `${f.fingerprint}-${f.path}-${f.line}`}
                        renderCard={(f: QualityFinding) => (
                            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg border bg-card p-2.5 text-sm">
                                <SeverityBadge severity={f.severity} />
                                <span className="font-mono text-xs break-all">
                                    {f.path}
                                    {num(f.line) > 0 ? `:${num(f.line)}` : ''}
                                </span>
                                <span className="min-w-0 basis-full break-words text-muted-foreground sm:flex-1 sm:basis-0">{f.message}</span>
                            </div>
                        )}
                    />
                )}
                {total > (d.newFindings ?? []).length && (
                    <p className="text-xs text-muted-foreground">Flow keeps the first {(d.newFindings ?? []).length} of {total}; the check run on GitHub has the rest.</p>
                )}
            </div>
        </>
    );
}
