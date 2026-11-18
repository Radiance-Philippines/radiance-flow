/*
 * What each page loads: the admin's controllers' `index`/`show` methods, in the browser. A loader gets the route's
 * params and the query string and gives `now` (props known at once) and `deferred` (props read from Flow after the
 * page shows: a skeleton meanwhile, and `{error, offline}` if Flow refuses or can't be reached).
 */
import { filled } from '@/lib/actions';
import { api } from '@/lib/api';
import { applied, listQuery, paginateRows } from '@/lib/listquery';
import { pager } from '@/lib/pager';
import type { LiveLine } from '@/components/flow/types';

type Any = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

export type LoaderCtx = { params: Record<string, string | undefined>; search: URLSearchParams };

export type Loaded = {
    now: Record<string, unknown>;
    deferred: Record<string, (() => Promise<unknown>) | null>;
};

export type Loader = (ctx: LoaderCtx) => Loaded;

export const JOB_TABS = {
    recent: {},
    pending: { state: 'JOB_STATE_PENDING' },
    running: { state: 'JOB_STATE_RUNNING' },
    completed: { state: 'JOB_STATE_COMPLETED' },
    failed: { state: 'JOB_STATE_FAILED' },
    silenced: { silenced: true },
} as const;

export type JobTab = keyof typeof JOB_TABS;

export const STARTER =
    'name: my-pipeline\ndescription: What this pipeline does\nparams:\n  target:\n    type: string\n    default: demo\nsteps:\n  build:\n    job: example.build\n  deploy:\n    needs: [build]\n    job: example.deploy\n';

const slimJob = (job: Any): Any => {
    if (job.spec) delete job.spec.payload;
    delete job.checkpoint;

    return job;
};

const slimRun = (run: Any): Any => {
    delete run.triggerBody;

    return run;
};

const param = (search: URLSearchParams, key: string): string | null => {
    const v = search.get(key);

    return v !== null && v !== '' ? v : null;
};

export const overview: Loader = () => ({
    now: {},
    deferred: {
        data: async () => {
            const [ov, metrics, alerts] = await Promise.all([
                api<Any>('Monitor/Overview'),
                api<Any>('Monitor/Metrics', { kind: 'queue', from: Date.now() - 3_600_000 }),
                api<Any>('Monitor/Alerts', { openOnly: true, page: { size: 100 } }),
            ]);

            return { overview: ov, metrics: metrics.points ?? [], alerts: alerts.alerts ?? [] };
        },
    },
});

export const ALERT_STATES = ['open', 'closed', 'all'] as const;

export type AlertState = (typeof ALERT_STATES)[number];

/** The Alerts page: open (default) | closed | all, one kind or every kind, and the search box */
export const alerts: Loader = ({ search }) => {
    const asked = search.get('state') ?? '';
    const state: AlertState = (ALERT_STATES as readonly string[]).includes(asked) ? (asked as AlertState) : 'open';
    const kind = param(search, 'kind');
    const list = listQuery(search);

    return {
        now: { state, kind },
        deferred: {
            alerts: () =>
                pager.page<Any>(
                    list,
                    'Monitor/Alerts',
                    filled({ state: state === 'all' ? null : state, kind, search: list.search }),
                    'alerts',
                ),
        },
    };
};

export const jobs: Loader = ({ search }) => {
    const asked = search.get('state') ?? '';
    const tab: JobTab = asked in JOB_TABS ? (asked as JobTab) : 'recent';
    const list = listQuery(search);

    return {
        now: { tab },
        deferred: {
            jobs: () =>
                pager.page<Any>(list, 'Jobs/List', filled({ ...JOB_TABS[tab], search: list.search }), 'jobs', slimJob),
        },
    };
};

export const pipelines: Loader = ({ search }) => {
    const view = search.get('view') === 'runs' ? 'runs' : 'pipelines';
    const list = listQuery(search, { prefix: view === 'runs' ? 'runs_' : '' });

    return {
        now: { view },
        deferred: (view === 'runs'
            ? { pipelines: null, runs: () => pager.page<Any>(list, 'Pipelines/ListRuns', {}, 'runs', slimRun) }
                : {
                      runs: null,
                      pipelines: () =>
                          pager.page<Any>(
                              list,
                              'Pipelines/List',
                              filled({ search: list.search }),
                              'pipelines',
                              (p) => {
                                  delete p.yaml;

                                  return p;
                              },
                          ),
                  }) as Loaded['deferred'],
    };
};

export const pipelineNew: Loader = () => ({
    now: { name: null, starter: STARTER },
    deferred: { pipeline: null, runs: null },
});

export const pipeline: Loader = ({ params, search }) => {
    const name = params.name ?? '';
    const list = listQuery(search, { prefix: 'runs_' });

    return {
        now: { name, starter: STARTER },
        deferred: {
            pipeline: () => api<Any>('Pipelines/Get', { name }),
            runs: () => pager.page<Any>(list, 'Pipelines/ListRuns', { pipeline: name }, 'runs', slimRun),
        },
    };
};

export const run: Loader = ({ params }) => ({
    now: { id: params.id ?? '' },
    deferred: { run: () => api<Any>('Pipelines/GetRun', { id: params.id ?? '' }) },
});

export const schedules: Loader = ({ search }) => {
    const list = listQuery(search, { prefix: 'schedules_' });
    const history = listQuery(search, { prefix: 'history_' });
    const selected = param(search, 'history');

    return {
        now: { selected },
        deferred: {
            schedules: () => pager.page<Any>(list, 'Schedules/List', {}, 'schedules'),
            history:
                selected === null
                    ? null
                    : () => pager.page<Any>(history, 'Schedules/History', { name: selected }, 'fires'),
        },
    };
};

/** A variable group as the page uses it: counts are numbers, `usedBy` is always a list */
const groupRow = (g: Any): Any => ({
    name: g.name,
    description: g.description ?? '',
    secrets: Number(g.secrets ?? 0),
    variables: Number(g.variables ?? 0),
    usedBy: (g.usedBy ?? []) as string[],
    createdAt: g.createdAt,
    updatedAt: g.updatedAt,
    updatedBy: g.updatedBy,
});

/**
 * Secrets and variables of one scope (`org`, `repo:<owner/name>`, `pipeline:<name>` or `group:<name>`), the scopes to
 * pick from, and, on the Variable groups tab (`?tab=groups`), the groups. A group's own page is `?scope=group:<name>`.
 */
export const secrets: Loader = ({ search }) => {
    const scope = param(search, 'scope') ?? 'org';
    const groupName = scope.startsWith('group:') ? scope.slice(6) : null;
    const tab =
        search.get('tab') === 'variables' ? 'variables' : search.get('tab') === 'groups' && groupName === null ? 'groups' : 'secrets';
    const sl = listQuery(search, { prefix: 'secrets_' });
    const vl = listQuery(search, { prefix: 'vars_' });
    const gl = listQuery(search, { prefix: 'groups_' });

    return {
        now: { scope, tab },
        deferred: {
            // only what the page shows is asked for
            groups: tab === 'groups' ? () => pager.page<Any>(gl, 'Secrets/ListGroups', filled({ query: gl.search }), 'groups', groupRow) : null,
            group:
                groupName === null
                    ? null
                    : async () => {
                          const r = await api<Any>('Secrets/ListGroups', { query: groupName, page: { size: 500 } });
                          const g = ((r.groups ?? []) as Any[]).find((x) => x.name === groupName);

                          return g ? groupRow(g) : null;
                      },
            secrets: tab === 'groups' ? null : () => pager.page<Any>(sl, 'Secrets/ListSecrets', filled({ scope, query: sl.search }), 'secrets'),
            variables:
                tab === 'groups' ? null : () => pager.page<Any>(vl, 'Secrets/ListVariables', filled({ scope, query: vl.search }), 'variables'),
            scopes: async () => {
                const [ps, st, sc] = await Promise.all([
                    api<Any>('Pipelines/List', { page: { size: 500 } }),
                    api<Any>('Secrets/ListSecrets', { scope: 'org', page: { size: 1 } }),
                    // every scope that has saved values (#36): without it the picker still works from the pipelines alone
                    api<Any>('Secrets/ListScopes', {}).catch(() => ({}) as Any),
                ]);

                return {
                    pipelines: ((ps.pipelines ?? []) as Any[]).map((p) => ({ name: p.name, repo: p.repo ?? '' })),
                    saved: ((sc.scopes ?? []) as Any[]).map((s) => ({
                        scope: String(s.scope),
                        secrets: Number(s.secrets ?? 0),
                        variables: Number(s.variables ?? 0),
                        exists: s.exists === true,
                    })),
                    storeReady: st.storeReady === true,
                };
            },
        },
    };
};

export const webhooks: Loader = ({ search }) => {
    const hooks = listQuery(search, { prefix: 'hooks_' });
    const outbound = listQuery(search, { prefix: 'outbound_' });
    const deliveries = listQuery(search, { prefix: 'deliveries_' });
    const hook = param(search, 'hook');
    const isOut = search.get('direction') === 'outbound';

    return {
        now: { hook, direction: isOut ? 'outbound' : 'inbound' },
        deferred: {
            hooks: () => pager.page<Any>(hooks, 'Hooks/List', {}, 'hooks'),
            outbound: () => pager.page<Any>(outbound, 'Hooks/ListOutbound', {}, 'webhooks'),
            deliveries:
                hook === null
                    ? null
                    : () =>
                          pager.page<Any>(
                              deliveries,
                              'Hooks/Deliveries',
                              filled({ hookId: hook, outbound: isOut ? true : null }),
                              'deliveries',
                          ),
        },
    };
};

export const events: Loader = ({ search }) => {
    const topics = listQuery(search, { prefix: 'topics_' });
    const subs = listQuery(search, { prefix: 'subs_' });
    const topic = param(search, 'topic');

    return {
        now: { topic },
        deferred: {
            topics: () => pager.page<Any>(topics, 'Events/ListTopics', {}, 'topics'),
            subscriptions: () =>
                pager.page<Any>(subs, 'Events/ListSubscriptions', filled({ topic }), 'subscriptions'),
        },
    };
};

export const runners: Loader = ({ search }) => {
    const list = listQuery(search, { perPage: 25 });

    return {
        now: {},
        deferred: {
            runners: () => pager.page<Any>(list, 'Monitor/Runners', filled({ search: list.search }), 'runners'),
        },
    };
};

export const runner: Loader = ({ params, search }) => {
    const id = params.id ?? '';
    const jobs = listQuery(search, { prefix: 'jobs_' });

    return {
        now: { id },
        deferred: {
            detail: () => api<Any>('Monitor/Runner', { id }),
            // Jobs/List names a runner by its name
            jobs: async () => {
                const found = ((await api<Any>('Monitor/Runner', { id })).runner ?? {}) as Any;

                return pager.page<Any>(jobs, 'Jobs/List', { runner: String(found.name ?? id) }, 'jobs', slimJob);
            },
        },
    };
};

export const register: Loader = () => ({ now: {}, deferred: {} });

const LIVE_SORTS = {
    app: 'app',
    topic: 'topic',
    key: 'key',
    lines: 'lines',
    people: 'people',
    buffered: 'buffered',
    lastAt: 'lastAt',
};

export const liveLines: Loader = ({ search }) => {
    const list = listQuery(search, { sorts: LIVE_SORTS });

    return {
        now: {},
        deferred: {
            data: async () => {
                const answer = await api<Any>('Monitor/LiveLines');
                const rows: LiveLine[] = ((answer.lines ?? []) as Any[]).map((r) => ({
                    app: String(r.app ?? ''),
                    topic: String(r.topic ?? ''),
                    key: String(r.key ?? ''),
                    lines: Number(r.lines ?? 0) || 0,
                    people: Number(r.people ?? 0) || 0,
                    buffered: Number(r.buffered ?? 0) || 0,
                    lastOffset: String(r.lastOffset ?? '0'),
                    lastAt: Number(r.lastAt ?? 0) || 0,
                }));

                return {
                    lines: paginateRows(list, rows as unknown as Any[], ['app', 'topic', 'key']),
                    total: Number(answer.total ?? 0) || 0,
                    cap: Number(answer.cap ?? 0) || 0,
                };
            },
        },
    };
};

export const repositories: Loader = ({ search }) => {
    const list = listQuery(search, { perPage: 25 });

    return {
        now: { notice: { connected: search.get('connected') === '1', error: search.get('github_error') ?? '' } },
        deferred: {
            app: () => api<Any>('Github/GetApp'),
            repos: () => pager.page<Any>(list, 'Github/ListRepos', filled({ search: list.search }), 'repos'),
        },
    };
};

export const repository: Loader = ({ params, search }) => {
    const name = `${params.owner ?? ''}/${params.name ?? ''}`;
    const tab = search.get('tab') === 'quality' ? 'quality' : 'overview';
    const tool = param(search, 'f_tool');
    const severity = param(search, 'f_severity');
    const asked = search.get('f_state');
    const state = asked === 'fixed' || asked === 'all' ? asked : 'open';
    const findingsList = listQuery(search, { prefix: 'f_', perPage: 10 });
    const coverageList = listQuery(search, { prefix: 'cov_', perPage: 10, sorts: { path: 'path', lines: 'lines', branches: 'branches' } });

    return {
        now: { name, tab, filters: { tool, severity, state } },
        deferred: {
            detail: () => api<Any>('Github/GetRepo', { fullName: name }),
            quality: tab === 'quality' ? () => api<Any>('Quality/GetRepo', { fullName: name }) : null,
            findings:
                tab === 'quality'
                    ? async () => {
                          // the tools the filter offers come with any page; one small call asks for just them
                          const [page, names] = await Promise.all([
                              pager.page<Any>(findingsList, 'Quality/ListFindings', filled({ fullName: name, tool, severity, state }), 'findings'),
                              api<Any>('Quality/ListFindings', { fullName: name, state: 'all', page: { size: 1 } }),
                          ]);

                          return { ...page, tools: (names.tools as string[] | undefined) ?? [] };
                      }
                    : null,
            coverage:
                tab === 'quality'
                    ? () =>
                          pager.page<Any>(
                              coverageList,
                              'Quality/ListCoverage',
                              filled({ fullName: name, sort: coverageList.sort ?? 'lines', desc: coverageList.dir === 'desc' }),
                              'files',
                          )
                    : null,
        },
    };
};

export { applied };
