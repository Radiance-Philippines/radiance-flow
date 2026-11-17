/*
 * Flow's own short names, in plain words for the screens: webhook event names ("pull_request"), what a schedule's fire
 * did ("dispatched"), and so on. An unknown name is made readable (underscores and dashes to spaces, capital first).
 */
const EVENTS: Record<string, string> = {
    push: 'Push',
    pull_request: 'Pull request',
    check_run: 'Check run',
    check_suite: 'Check suite',
    installation: 'Installation',
    installation_repositories: 'Installation change',
    workflow_run: 'Workflow run',
    create: 'Branch or tag created',
    delete: 'Branch or tag deleted',
    release: 'Release',
    ping: 'Ping',
};

const spaced = (s: string): string => {
    const t = s.replaceAll(/[_-]+/g, ' ').trim();

    return t === '' ? '' : t.charAt(0).toUpperCase() + t.slice(1);
};

/** "pull_request" → "Pull request" */
export const eventName = (event?: string): string => (event ? (EVENTS[event] ?? spaced(event)) : 'Event');

const FIRES: Record<string, string> = {
    dispatched: 'ran',
    'caught-up': 'ran late, after Flow was down',
    missed: 'missed',
    skipped: 'skipped',
    failed: 'failed',
};

/** What a schedule's fire did: "dispatched" → "ran" */
export const fireOutcome = (outcome?: string): string => (outcome ? (FIRES[outcome] ?? spaced(outcome).toLowerCase()) : '—');
