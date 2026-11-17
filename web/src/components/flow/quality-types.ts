/*
 * What Flow's Quality service sends (proto/radiance/flow/v1/quality.proto as proto3 JSON): int64 as strings, zero
 * values left out. Percentages are doubles; -1 means "not reported". Nothing here is HTML: every text is shown as text.
 */

export type QualitySettings = { fullName?: string; failSeverity?: string; minCoverage?: number };

export type QualitySummary = {
    runId?: string;
    pipeline?: string;
    sha?: string;
    ref?: string;
    pr?: string;
    at?: string;
    hasTests?: boolean;
    testsPassed?: string;
    testsFailed?: string;
    testsSkipped?: string;
    hasCoverage?: boolean;
    linesPct?: number;
    branchesPct?: number;
    diffPct?: number;
    hasLint?: boolean;
    lintErrors?: string;
    lintWarnings?: string;
    hasSecurity?: boolean;
    critical?: string;
    high?: string;
    medium?: string;
    low?: string;
    info?: string;
    /** passed | failed | none */
    verdict?: string;
    verdictReason?: string;
    dropped?: string;
};

export type QualityRepo = {
    settings?: QualitySettings;
    latest?: QualitySummary;
    trend?: QualitySummary[];
    defaultBranch?: string;
};

export type QualityFinding = {
    kind?: string;
    tool?: string;
    rule?: string;
    severity?: string;
    path?: string;
    line?: string;
    message?: string;
    fingerprint?: string;
};

export type FindingRow = { finding?: QualityFinding; state?: string; sha?: string };

export type FileCoverage = {
    path: string;
    linesTotal?: string;
    linesHit?: string;
    branchesTotal?: string;
    branchesHit?: string;
};

export type QualityPull = {
    settings?: QualitySettings;
    latest?: QualitySummary;
    newFindings?: QualityFinding[];
    newTotal?: string;
    worstFiles?: FileCoverage[];
};

export const SEVERITIES = ['critical', 'high', 'medium', 'low', 'info'] as const;

/** A percentage in the words the page shows. -1 is "not reported" (always sent); an absent value is a real 0 (proto3 JSON leaves zeros out). */
export const pct = (v?: number): string => ((v ?? 0) < 0 ? '–' : `${(v ?? 0).toFixed(1)}%`);
