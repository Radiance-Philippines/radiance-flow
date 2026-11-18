/*
 * The app's addresses, in the shape the ported pages already use (`flow.jobs.index.url({ query })`).
 * Page routes are real paths. Calls that change something (or read one thing for a sheet) are `/__a/<name>/<id>`
 * addresses that `router.post/put/delete` and `flowJson` hand to the actions (lib/actions.ts); they never leave the app.
 */

type Query = Record<string, string | number | boolean | null | undefined>;
type Opts = { query?: Query };

const enc = encodeURIComponent;

export function withQuery(path: string, query?: Query): string {
    const sp = new URLSearchParams();

    for (const [k, v] of Object.entries(query ?? {})) {
        if (v !== null && v !== undefined && v !== '' && v !== false) {
            sp.set(k, String(v));
        }
    }

    const qs = sp.toString();

    return qs === '' ? path : `${path}?${qs}`;
}

/** A route: callable and with `.url()`, both give the address */
function route<P extends Record<string, string> | void = void>(
    build: (p: P) => string,
): ((p?: (P extends void ? object : P) & Opts) => string) & {
    url: (p?: (P extends void ? object : P) & Opts) => string;
} {
    const fn = (p?: (P extends void ? object : P) & Opts): string =>
        withQuery(build(p as P), (p as Opts | undefined)?.query);

    return Object.assign(fn, { url: fn });
}

const action = (name: string) =>
    route<{ id?: string; name?: string }>((p) => {
        const key = p?.id ?? p?.name;

        return `/__a/${name}${key !== undefined ? `/${enc(key)}` : ''}`;
    });

export const flow = {
    overview: route(() => '/'),
    jobs: {
        index: route(() => '/jobs'),
        show: route<{ id: string }>((p) => `/jobs/${enc(p.id)}`),
        detail: action('jobs.show'),
        retry: action('jobs.retry'),
        cancel: action('jobs.cancel'),
        destroy: action('jobs.destroy'),
    },
    alerts: {
        index: route(() => '/alerts'),
        show: route<{ id: string }>((p) => `/alerts/${enc(p.id)}`),
        close: action('alerts.close'),
        reopen: action('alerts.reopen'),
    },
    pipelines: {
        index: route(() => '/pipelines'),
        create: route(() => '/pipelines/new'),
        show: route<{ name: string }>((p) => `/pipelines/${enc(p.name)}`),
        validate: action('pipelines.validate'),
        save: action('pipelines.save'),
        destroy: action('pipelines.destroy'),
        start: action('pipelines.start'),
        runs: {
            show: route<{ id: string }>((p) => `/runs/${enc(p.id)}`),
            approve: action('pipelines.approve'),
            rerun: action('pipelines.rerun'),
            cancel: action('pipelines.cancel'),
        },
    },
    schedules: {
        index: route(() => '/schedules'),
        save: action('schedules.save'),
        enable: action('schedules.enable'),
        run: action('schedules.run'),
        destroy: action('schedules.destroy'),
    },
    webhooks: {
        index: route(() => '/webhooks'),
        save: action('webhooks.save'),
        rotate: action('webhooks.rotate'),
        destroy: action('webhooks.destroy'),
        outbound: {
            save: action('webhooks.outbound.save'),
            destroy: action('webhooks.outbound.destroy'),
        },
    },
    secrets: {
        index: route(() => '/secrets'),
        put: action('secrets.put'),
        destroy: action('secrets.destroy'),
        variables: { put: action('variables.put'), destroy: action('variables.destroy') },
        groups: { put: action('groups.put'), destroy: action('groups.destroy') },
    },
    events: route(() => '/events'),
    runners: {
        index: route(() => '/runners'),
        show: route<{ id: string }>((p) => `/runners/${enc(p.id)}`),
        register: route(() => '/runners/register'),
        lookup: action('runners.lookup'),
        registrations: { store: action('runners.registrations.store') },
        https: { store: action('runners.https.store') },
        action: action('runners.action'),
    },
    liveLines: route(() => '/live-lines'),
    repositories: {
        index: route(() => '/repositories'),
        show: route<{ repo: string }>((p) => `/repositories/${p.repo.split('/').map(enc).join('/')}`),
        refresh: action('github.refresh'),
    },
    quality: {
        settings: action('quality.settings'),
    },
};

export default flow;

/** `/__a/jobs.retry/01H…?x=1` → ["jobs.retry", "01H…", URLSearchParams] */
export function parseAction(url: string): { name: string; key: string; query: URLSearchParams } | null {
    const [path, qs = ''] = url.split('?');
    const m = /^\/__a\/([^/]+)(?:\/(.*))?$/.exec(path);

    return m ? { name: m[1], key: m[2] ? decodeURIComponent(m[2]) : '', query: new URLSearchParams(qs) } : null;
}
