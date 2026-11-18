/*
 * What the admin's Flow controllers did around each change, now in the browser: build the request Flow wants, call it,
 * and say what happened (a toast, a secret shown once, where to go next). The owner gate is Flow's own (it refuses
 * staff with `permission_denied`); the controls are also disabled for staff in the pages.
 *
 * A secret (a hook's, a registration code, a rotated token) comes straight from the response and is shown once; it is
 * never stored.
 */
import type { SecretOnce } from '@/components/flow/types';
import { api, ApiError, plain } from '@/lib/api';
import { flow, parseAction } from '@/lib/routes';

export type Result = { message: string; secret?: SecretOnce; to?: string };

type Data = Record<string, unknown>;
type Answer = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

/** A refusal on one field (the answer to show under it) */
export class FieldFailure extends Error {
    constructor(
        public readonly field: string,
        message: string,
    ) {
        super(message);
    }
}

/** The body without its empty fields */
export const filled = (body: Data): Data =>
    Object.fromEntries(
        Object.entries(body).filter(
            ([, v]) =>
                v !== null &&
                v !== undefined &&
                v !== '' &&
                !(Array.isArray(v) && v.length === 0) &&
                !(typeof v === 'object' && !Array.isArray(v) && Object.keys(v as object).length === 0),
        ),
    );

/** A proto3 map of strings: an empty one is left out */
export function toMap(values: unknown): Record<string, string> | undefined {
    if (values === null || typeof values !== 'object') {
        return undefined;
    }

    const entries = Object.entries(values as Data).map(([k, v]) => [k, String(v)] as const);

    return entries.length === 0 ? undefined : Object.fromEntries(entries);
}

/** A comma or line separated list typed in a field */
export function toList(text: unknown): string[] | undefined {
    const items = String(text ?? '')
        .split(/[\s,]+/)
        .map((s) => s.trim())
        .filter(Boolean);

    return items.length === 0 ? undefined : items;
}

const str = (v: unknown): string => (typeof v === 'string' ? v : '');

const secretOf = (title: string, answer: Answer): SecretOnce => ({
    title,
    fields: [
        { label: 'Secret', value: str(answer.secret) },
        ...(str(answer.url) !== '' ? [{ label: 'URL', value: str(answer.url) }] : []),
    ],
});

/** A secret's or variable's name: letters, digits and _, not starting with a digit, at most 64 (any case) */
export const SECRET_NAME = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;

function secretName(v: unknown): string {
    const name = String(v ?? '').trim();

    if (!SECRET_NAME.test(name)) {
        throw new FieldFailure('name', 'Use letters, digits and _ (not starting with a digit), up to 64.');
    }

    return name.toUpperCase();
}

/** A variable group's name (what a pipeline's `groups:` says): lower case letters, digits and -, starting with a letter */
export const GROUP_NAME = /^[a-z][a-z0-9-]{0,63}$/;

type Handler = (key: string, data: Data) => Promise<Result>;

const call = (method: Parameters<typeof api>[0], body: Data = {}): Promise<Answer> => api<Answer>(method, body);

const ACTIONS = ['approve', 'reject', 'pause', 'drain', 'resume', 'rotate_token', 'remove'];

export const handlers: Record<string, Handler> = {
    'github.refresh': async () => {
        const r = await call('Github/Refresh');

        return { message: `Read ${Number(r.repos ?? 0)} repositories from ${Number(r.installations ?? 0)} installation(s).` };
    },

    'alerts.close': async (id) => {
        await call('Admin/CloseAlert', { id });

        return { message: 'Alert closed.' };
    },
    'alerts.reopen': async (id) => {
        await call('Admin/ReopenAlert', { id });

        return { message: 'Alert reopened.' };
    },

    'jobs.retry': async (id) => {
        await call('Jobs/Retry', { id });

        return { message: 'The job runs again.' };
    },
    'jobs.cancel': async (id) => {
        await call('Jobs/Cancel', { id });

        return { message: 'The job is cancelled.' };
    },
    'jobs.destroy': async (id) => {
        await call('Jobs/Delete', { id });

        return { message: 'The job is deleted.' };
    },

    'pipelines.save': async (_k, d) => {
        const repo = d.source === 'repo';

        if (repo && String(d.message ?? '').trim() === '') {
            throw new FieldFailure('message', 'Write a commit message: the change is committed back to the repo.');
        }

        const p = await call(
            'Pipelines/Put',
            filled({
                yaml: d.yaml,
                source: repo ? 'PIPELINE_SOURCE_REPO' : 'PIPELINE_SOURCE_FLOW',
                repo: d.repo,
                path: d.path,
                sha: d.sha,
                ref: d.ref,
                commit: repo ? true : null,
                message: repo ? d.message : null,
            }),
        );

        return {
            message: repo ? 'Saved and committed to the repo.' : 'Pipeline saved.',
            to: flow.pipelines.show.url({ name: str(p.name) || 'new' }),
        };
    },
    'pipelines.destroy': async (name) => {
        await call('Pipelines/Delete', { name });

        return { message: 'Pipeline deleted.', to: flow.pipelines.index.url() };
    },
    'pipelines.start': async (name, d) => {
        const run = await call(
            'Pipelines/Run',
            filled({ pipeline: name, params: toMap(d.params), requestId: str(d.requestId) }),
        );

        return { message: 'The run has started.', to: flow.pipelines.runs.show.url({ id: str(run.id) }) };
    },
    'pipelines.approve': async (id, d) => {
        const reject = d.reject === true;

        await call(
            'Pipelines/Approve',
            filled({ runId: id, step: d.step, paramsHash: d.paramsHash, reject: reject ? true : null }),
        );

        return { message: reject ? 'Step rejected.' : 'Step approved.' };
    },
    'pipelines.rerun': async (id) => {
        await call('Pipelines/RerunFailed', { id });

        return { message: 'Running the failed steps again.' };
    },
    'pipelines.cancel': async (id) => {
        await call('Pipelines/Cancel', { id });

        return { message: 'The run is cancelled.' };
    },

    'runners.registrations.store': async (_k, d) => {
        const r = await call(
            'Admin/CreateRegistration',
            filled({
                kind: d.kind,
                name: d.name,
                labels: toList(d.labels),
                queues: toList(d.queues),
                jobNames: toList(d.jobNames),
                capacity: d.capacity ? Number(d.capacity) : null,
            }),
        );

        return {
            message: 'Registration code made. It is good for one hour.',
            secret: {
                title: 'Registration code',
                fields: [
                    { label: 'One-time code (valid 1 hour)', value: str(r.code) },
                    { label: 'Command (run on the machine; paste the code when asked)', value: str(r.command) },
                ],
                name: str(r.name) || str(d.name),
                expiresAt: str(r.expiresAt),
            },
        };
    },
    'runners.https.store': async (_k, d) => {
        const r = await call(
            'Admin/PutHttpsRunner',
            filled({
                name: d.name,
                url: d.url,
                labels: toList(d.labels),
                queues: toList(d.queues),
                jobNames: toList(d.jobNames),
                capacity: d.capacity ? Number(d.capacity) : null,
            }),
        );

        return {
            message: 'HTTPS runner added. Copy its signing secret now.',
            secret: {
                title: 'Signing secret',
                fields: [{ label: 'Signing secret', value: str(r.secret) }],
                name: str(d.name),
            },
        };
    },
    'runners.action': async (id, d) => {
        const action = String(d.action ?? '');

        if (!ACTIONS.includes(action)) {
            throw new FieldFailure('action', 'Unknown action.');
        }

        const r = await call('Admin/RunnerAction', { id, action: `RUNNER_ACTION_KIND_${action.toUpperCase()}` });
        const message: Record<string, string> = {
            approve: 'Runner approved.',
            reject: 'Runner rejected.',
            pause: 'Runner paused.',
            drain: 'Runner is draining.',
            resume: 'Runner resumed.',
            rotate_token: 'Token rotated. Copy it now.',
            remove: 'Runner removed.',
        };

        return {
            message: message[action],
            ...(action === 'rotate_token'
                ? { secret: { title: 'New runner token', fields: [{ label: 'Token', value: str(r.secret) }] } }
                : {}),
            ...(action === 'remove' ? { to: flow.runners.index.url() } : {}),
        };
    },

    'schedules.save': async (_k, d) => {
        const target = d.target === 'pipeline' ? 'pipeline' : 'job';
        const schedule: Data = filled({
            name: d.name,
            cron: d.cron,
            timezone: d.timezone,
            params: toMap(d.params),
            overlap: `OVERLAP_${String(d.overlap ?? 'skip').toUpperCase()}`,
            catchUp: `CATCH_UP_${String(d.catchUp ?? 'none').toUpperCase()}`,
            catchUpWindowS: Number(d.catchUpWindowS) || null,
            jitterS: Number(d.jitterS) || null,
            enabled: d.enabled !== false,
            description: d.description,
        });

        schedule[target] =
            target === 'job' ? filled({ name: d.jobName, queue: d.queue }) : d.pipeline;

        await call('Schedules/Put', schedule);

        return { message: 'Schedule saved.' };
    },
    'schedules.enable': async (name, d) => {
        const on = d.enabled === true || d.enabled === 'true' || d.enabled === 1;

        await call('Schedules/SetEnabled', { name, enabled: on });

        return { message: on ? 'Schedule is on.' : 'Schedule is off.' };
    },
    'schedules.run': async (name) => {
        await call('Schedules/RunNow', { name });

        return { message: 'Started now.' };
    },
    'schedules.destroy': async (name) => {
        await call('Schedules/Delete', { name });

        return { message: 'Schedule deleted.' };
    },

    'webhooks.save': async (_k, d) => {
        const target = d.target === 'job' || d.target === 'repo' ? d.target : 'pipeline';
        const hook: Data = filled({
            name: d.name,
            auth: `HOOK_AUTH_${String(d.auth ?? 'github').toUpperCase()}`,
            ratePerMin: Number(d.ratePerMin) || null,
            paramMap: toMap(d.paramMap),
            enabled: true,
        });

        hook[target] =
            target === 'job' ? filled({ name: d.jobName, queue: d.queue }) : target === 'pipeline' ? d.pipeline : d.repo;

        const s = await call('Hooks/Put', hook);

        return { message: 'Webhook created. Copy its secret now.', secret: secretOf('Webhook secret', s) };
    },
    'webhooks.rotate': async (id) => {
        const s = await call('Hooks/RotateSecret', { id });

        return { message: 'Secret rotated. Copy it now.', secret: secretOf('New webhook secret', s) };
    },
    'webhooks.destroy': async (id) => {
        await call('Hooks/Delete', { id });

        return { message: 'Webhook deleted.' };
    },
    'webhooks.outbound.save': async (_k, d) => {
        const s = await call(
            'Hooks/PutOutbound',
            filled({ url: d.url, on: Array.isArray(d.on) ? d.on : [], enabled: true, description: d.description }),
        );

        return { message: 'Target added. Copy its secret now.', secret: secretOf('Target secret', s) };
    },
    'webhooks.outbound.destroy': async (id) => {
        await call('Hooks/DeleteOutbound', { id });

        return { message: 'Target deleted.' };
    },

    'quality.settings': async (_k, d) => {
        const min = Number(d.minCoverage ?? -1);

        if (!Number.isFinite(min) || min > 100) {
            throw new FieldFailure('minCoverage', 'A number from 0 to 100, or empty for no threshold.');
        }

        await call('Quality/PutSettings', { fullName: str(d.fullName), failSeverity: str(d.failSeverity), minCoverage: min });

        return { message: 'Quality settings saved.' };
    },
    'secrets.put': async (_k, d) => {
        const name = secretName(d.name);
        const value = String(d.value ?? '');

        if (value === '') {
            throw new FieldFailure('value', 'A secret needs a value.');
        }

        await call('Secrets/PutSecret', { scope: str(d.scope), name, value });

        return { message: `Secret ${name} saved. Its value can’t be read back.` };
    },
    'secrets.destroy': async (_k, d) => {
        await call('Secrets/DeleteSecret', { scope: str(d.scope), name: str(d.name) });

        return { message: `Secret ${str(d.name)} deleted.` };
    },
    'variables.put': async (_k, d) => {
        const name = secretName(d.name);

        await call('Secrets/PutVariable', { scope: str(d.scope), name, value: String(d.value ?? '') });

        return { message: `Variable ${name} saved.` };
    },
    'variables.destroy': async (_k, d) => {
        await call('Secrets/DeleteVariable', { scope: str(d.scope), name: str(d.name) });

        return { message: `Variable ${str(d.name)} deleted.` };
    },
    'groups.put': async (_k, d) => {
        const name = str(d.name).trim();

        if (!GROUP_NAME.test(name)) {
            throw new FieldFailure('name', 'Use lower case letters, digits and -, starting with a letter, up to 64.');
        }

        await call('Secrets/PutGroup', { name, description: String(d.description ?? '').trim() });

        return { message: `Variable group ${name} saved.` };
    },
    'groups.destroy': async (_k, d) => {
        await call('Secrets/DeleteGroup', { name: str(d.name) });

        return { message: `Variable group ${str(d.name)} deleted.` };
    },
};

/* ------------------------------------------------------------------------------------------ reads for a sheet */

const TAIL = 65536;

/** base64 → text; null when empty or not text */
export function bytes(base64: unknown): string | null {
    if (typeof base64 !== 'string' || base64 === '') {
        return null;
    }

    try {
        const bin = atob(base64);
        const raw = Uint8Array.from(bin, (c) => c.charCodeAt(0));
        const text = new TextDecoder('utf-8').decode(raw);

        return text === '' ? null : text;
    } catch {
        return null;
    }
}

const isJson = (text: string | null): boolean => {
    if (text === null) {
        return false;
    }

    try {
        JSON.parse(text);

        return true;
    } catch {
        return false;
    }
};

/** The last 64 KB of a log; the "Set up job" section that opens it stays whole */
export function tailOf(text: string): string {
    if (text.length <= TAIL) {
        return text;
    }

    const end = text.startsWith('::group::Set up job') ? text.indexOf('::endgroup::\n') : -1;

    if (end < 0) {
        return text.slice(-TAIL);
    }

    const head = text.slice(0, end + '::endgroup::\n'.length);

    return head + text.slice(head.length).slice(-TAIL);
}

/** Jobs/Get → the sheet's JobDetail: payload and each attempt's output tail as text */
export function jobDetail(detail: Answer): Answer {
    const payload = bytes(detail.job?.spec?.payload);

    if (detail.job?.spec) delete detail.job.spec.payload;
    if (detail.job) delete detail.job.checkpoint;

    detail.payloadText = payload;
    detail.payloadJson = isJson(payload);

    for (const attempt of (detail.attempts ?? []) as Answer[]) {
        const tail = bytes(attempt.outputTail);

        delete attempt.outputTail;
        attempt.outputText = tail === null ? null : tailOf(tail);
    }

    return detail;
}

export type Json<T> = { ok: boolean; status: number; data: T };

/** A read or a check that isn't a page: the job sheet, Validate, the runner lookup (what `flowJson` was) */
export async function readJson<T>(url: string, init: { method?: 'GET' | 'POST'; body?: unknown } = {}): Promise<Json<T>> {
    const a = parseAction(url);

    try {
        switch (a?.name) {
            case 'jobs.show':
                return { ok: true, status: 200, data: jobDetail(await call('Jobs/Get', { id: a.key })) as T };
            case 'runners.lookup': {
                const name = a.query.get('name') ?? '';
                const answer = await call('Monitor/Runners', { search: name, page: { size: 50 } });
                const found = ((answer.runners ?? []) as Answer[]).find((r) => r.name === name) ?? null;

                return { ok: true, status: 200, data: { runner: found } as T };
            }
            case 'pipelines.validate': {
                const yaml = String((init.body as Data | undefined)?.yaml ?? '');
                const answer = await call('Pipelines/Validate', { yaml });

                return {
                    ok: true,
                    status: 200,
                    data: { ok: Boolean(answer.ok), errors: answer.errors ?? [], parsed: answer.parsed ?? null } as T,
                };
            }
            default:
                return { ok: false, status: 404, data: { error: 'Not found.' } as T };
        }
    } catch (e) {
        const code = e instanceof ApiError ? e.code : 'internal';

        return {
            ok: false,
            status: code === 'not_found' ? 404 : 503,
            data: {
                ok: false,
                errors: [plain(e)],
                error: plain(e),
                offline: code === 'unavailable',
            } as T,
        };
    }
}
