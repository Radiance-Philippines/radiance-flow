/*
 * What Flow's Github service sends (proto/radiance/flow/v1/github.proto as proto3 JSON). The App's keys and secrets are
 * never part of it.
 */

export type GithubApp = {
    configured?: boolean;
    appId?: string;
    slug?: string;
    name?: string;
    htmlUrl?: string;
    installUrl?: string;
    settingsUrl?: string;
    org?: string;
    webhookUrl?: string;
    createdAt?: string;
    installations?: number;
    repos?: number;
    connectUrl?: string;
    personalToken?: boolean;
    lastEventAt?: string;
    lastEvent?: string;
    rateLimits?: RateLimit[];
};

/** GitHub's REST limit for one credential Flow uses, from its last answer (proto GithubApp.rate_limits). */
export type RateLimit = {
    /** `app:<installation id>`, `app-jwt` or `personal`: a label, never a token */
    credential: string;
    /** -1 = not seen yet (int64 values arrive as strings) */
    limit?: string | number;
    remaining?: string | number;
    /** UTC epoch seconds */
    resetAt?: string | number;
    resource?: string;
    updatedAt?: string | number;
    /** epoch seconds: Flow holds this credential's calls back until then */
    blockedUntil?: string | number;
};

export type RepoSummary = {
    fullName: string;
    installationId?: string;
    account?: string;
    defaultBranch?: string;
    pipelines?: number;
    /** -1 (or absent as 0 with no event) = not read yet */
    flowFiles?: number;
    lastEventAt?: string;
    lastEvent?: string;
    lastRunState?: string;
    lastRunAt?: string;
};

export type RepoPipeline = { name: string; path?: string; sha?: string; ref?: string; updatedAt?: string };

export type RepoRun = {
    id: string;
    pipeline: string;
    number?: string;
    state?: string;
    trigger?: string;
    sha?: string;
    ref?: string;
    createdAt?: string;
    finishedAt?: string;
};

export type RepoPull = {
    number: string;
    title?: string;
    author?: string;
    url?: string;
    headSha?: string;
    checkState?: 'none' | 'running' | 'passed' | 'failed' | string;
    runs?: RepoRun[];
};

export type RepoDetail = {
    repo: RepoSummary;
    pipelines?: RepoPipeline[];
    runs?: RepoRun[];
    pulls?: RepoPull[];
    pullsError?: string;
    flowError?: string;
    flowPaths?: string[];
    htmlUrl?: string;
};

/** The setup state of a repo, in the words the page shows */
export function setupOf(r: RepoSummary): { tone: 'ok' | 'warn' | 'idle'; label: string; detail: string } {
    const files = r.flowFiles ?? -1;
    const seen = Number(r.lastEventAt ?? 0) > 0;

    if (files === 0 || (files < 0 && (r.pipelines ?? 0) === 0 && seen)) {
        return { tone: 'warn', label: 'No .flow folder yet', detail: 'Add .flow/*.yml to the default branch.' };
    }

    if (!seen) {
        return { tone: 'idle', label: 'No event yet', detail: 'GitHub has not sent anything for this repo yet.' };
    }

    return { tone: 'ok', label: 'Webhook OK', detail: 'GitHub is sending this repository’s events to Flow.' };
}
