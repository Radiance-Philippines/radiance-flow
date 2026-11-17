/*
 * What Radiance Flow sends (radiance-flow/proto/radiance/flow/v1/*.proto as proto3 JSON): lowerCamelCase, enums as
 * names, int64 as strings (read them with num()), zero values left out (every field may be missing). Times are unix
 * milliseconds.
 */
import type { Paged } from '@/components/data-table';

export type FlowError = { error: string; offline: boolean; denied?: boolean; ended?: boolean };

/** A deferred prop: not here yet (undefined), Flow's answer, or why there is none */
export type Answer<T> = T | FlowError | undefined;

export const isError = <T>(a: Answer<T>): a is FlowError =>
    a !== undefined && a !== null && typeof a === 'object' && 'error' in a;

export const num = (v: unknown): number => Number(v ?? 0) || 0;

export type JobSpec = {
    name?: string;
    queue?: string;
    contentType?: string;
    tags?: string[];
    priority?: number;
    runAt?: string;
    maxAttempts?: number;
    backoffS?: number[];
    timeoutS?: number;
    uniqueKey?: string;
    runsOn?: string[];
    heavy?: boolean;
    params?: Record<string, string>;
};

export type Job = {
    id: string;
    spec?: JobSpec;
    state?: string;
    attempts?: number;
    createdAt?: string;
    updatedAt?: string;
    finishedAt?: string;
    lastError?: string;
    outputs?: Record<string, string>;
    batchId?: string;
    pipelineRun?: string;
    pipelineStep?: string;
    app?: string;
    runner?: string;
    nextTryAt?: string;
    waitMs?: string;
};

export type Attempt = {
    number?: number;
    runner?: string;
    startedAt?: string;
    endedAt?: string;
    state?: string;
    error?: string;
    outputText?: string | null;
    id?: string;
};

export type JobDetail = {
    job: Job;
    attempts?: Attempt[];
    payloadText: string | null;
    payloadJson: boolean;
};

export type QueueStat = {
    name: string;
    pending?: string;
    running?: string;
    delayed?: string;
    longestWaitMs?: string;
    paused?: boolean;
    waitAlertS?: number;
};

export type Overview = {
    status?: string;
    version?: string;
    upS?: string;
    jobsPerMinute?: number;
    pending?: string;
    running?: string;
    failed7d?: string;
    completed1h?: string;
    queues?: QueueStat[];
    runnersOnline?: number;
    runnersTotal?: number;
    liveLines?: number;
    rss?: string;
    cpuPct?: number;
    alertsOpen?: number;
};

export type MetricPoint = {
    at?: string;
    name?: string;
    count?: string;
    failed?: string;
    runtimeAvgMs?: number;
    waitAvgMs?: number;
    bytes?: string;
    lag?: string;
};

export type Alert = {
    id: string;
    kind?: string;
    subject?: string;
    message?: string;
    at?: string;
    open?: boolean;
    closedAt?: string;
    closedBy?: string;
};

export type HostStats = {
    cpuPct?: number;
    memUsed?: string;
    memTotal?: string;
    load?: number[];
    cpus?: number;
};

export type Runner = {
    id: string;
    name: string;
    kind?: string;
    labels?: string[];
    queues?: string[];
    jobNames?: string[];
    capacity?: number;
    version?: string;
    host?: string;
    state?: string;
    lastHeartbeat?: string;
    currentJobs?: string[];
    doneToday?: string;
    failedToday?: string;
    avgRuntimeMs?: number;
    url?: string;
    stats?: HostStats;
    createdAt?: string;
    tokenLastUsed?: string;
    tokenLastIp?: string;
    offlineAlertS?: number;
    connectedAt?: string;
};

export type RunnerDetail = {
    runner: Runner;
    recent?: Job[];
    load?: MetricPoint[];
    uptimeS?: string;
};

export type ParamSpec = {
    name: string;
    type?: string;
    default?: string;
    choices?: string[];
    required?: boolean;
    pattern?: string;
    description?: string;
};

export type Pipeline = {
    name: string;
    yaml?: string;
    source?: string;
    repo?: string;
    path?: string;
    sha?: string;
    ref?: string;
    updatedAt?: string;
    updatedBy?: string;
    description?: string;
    params?: ParamSpec[];
    steps?: string[];
};

export type StepRun = {
    key: string;
    step?: string;
    state?: string;
    jobId?: string;
    outputs?: Record<string, string>;
    startedAt?: string;
    finishedAt?: string;
    error?: string;
    needs?: string[];
    approvedBy?: string;
    /** the runner of the step's job (current or last attempt) */
    runner?: string;
    matrix?: Record<string, string>;
};

export type Run = {
    id: string;
    pipeline?: string;
    number?: string;
    state?: string;
    params?: Record<string, string>;
    paramsHash?: string;
    trigger?: string;
    steps?: StepRun[];
    createdAt?: string;
    finishedAt?: string;
    startedBy?: string;
    sha?: string;
    outputs?: Record<string, string>;
};

export type Schedule = {
    name: string;
    cron?: string;
    timezone?: string;
    job?: JobSpec;
    pipeline?: string;
    params?: Record<string, string>;
    overlap?: string;
    catchUp?: string;
    catchUpWindowS?: number;
    jitterS?: number;
    enabled?: boolean;
    description?: string;
    nextAt?: string;
    lastAt?: string;
    lastStatus?: string;
    lastRef?: string;
    human?: string;
};

export type Fire = {
    schedule?: string;
    dueAt?: string;
    firedAt?: string;
    outcome?: string;
    ref?: string;
    state?: string;
};

export type Hook = {
    id: string;
    name?: string;
    job?: JobSpec;
    pipeline?: string;
    repo?: string;
    auth?: string;
    ratePerMin?: number;
    enabled?: boolean;
    url?: string;
    lastAt?: string;
    lastStatus?: string;
};

export type Outbound = {
    id: string;
    url?: string;
    on?: string[];
    enabled?: boolean;
    description?: string;
};

export type Delivery = {
    id: string;
    hookId?: string;
    at?: string;
    status?: number;
    outcome?: string;
    ref?: string;
};

export type Topic = {
    name: string;
    kind?: string;
    retentionS?: number;
    keepEvents?: number;
    lastOffset?: string;
    events1h?: string;
    bytes1h?: string;
    subscribers?: number;
    lag?: string;
};

export type Subscription = {
    id: string;
    topic?: string;
    key?: string;
    type?: string;
    job?: JobSpec;
    pipeline?: string;
    enabled?: boolean;
    app?: string;
};

export type LiveLine = {
    app: string;
    topic: string;
    key: string;
    lines: number;
    people: number;
    buffered: number;
    lastOffset: string;
    lastAt: number;
};

/** What the server flashes once after a change that made a secret */
export type SecretOnce = {
    title: string;
    fields: { label: string; value: string }[];
    name?: string;
    expiresAt?: string;
};

export type { Paged };
