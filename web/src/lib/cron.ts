/*
 * Cron in the browser, only to DRAW the schedules' next runs on the timeline (the server stays the one that fires them,
 * and its `nextAt` is still shown as the first upcoming dot). Reads what Flow's schedules hold: 5 fields
 * (minute hour day-of-month month day-of-week), 6 fields (seconds first), the @aliases, lists, ranges, steps and
 * month/weekday names, in the schedule's time zone. Day-of-month and day-of-week both restricted means "either", as in
 * Vixie cron. Anything fancier (L, W, #) is not read: parseCron says null and the row shows only the server's next run.
 */
export type Cron = {
    seconds: boolean[];
    minutes: boolean[];
    hours: boolean[];
    days: boolean[];
    months: boolean[];
    weekdays: boolean[];
    /** day-of-month and day-of-week are both restricted: a day matches when either does */
    either: boolean;
    /** the cron has a seconds field */
    hasSeconds: boolean;
};

const ALIASES: Record<string, string> = {
    '@yearly': '0 0 1 1 *',
    '@annually': '0 0 1 1 *',
    '@monthly': '0 0 1 * *',
    '@weekly': '0 0 * * 0',
    '@daily': '0 0 * * *',
    '@midnight': '0 0 * * *',
    '@hourly': '0 * * * *',
};

const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];
const WEEKDAYS = ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat'];

function value(token: string, names: string[], offset: number): number | null {
    const named = names.indexOf(token.toLowerCase());

    if (named >= 0) {
        return named + offset;
    }

    return /^\d+$/.test(token) ? Number(token) : null;
}

/** One field into the set of values it allows, or null when it uses something not read here */
function field(text: string, min: number, max: number, names: string[] = [], offset = 0): boolean[] | null {
    const set: boolean[] = Array.from({ length: max + 1 }, () => false);

    for (const part of text.split(',')) {
        const [range, stepText, extra] = part.split('/');

        if (extra !== undefined || part === '') {
            return null;
        }

        const step = stepText === undefined ? 1 : Number(stepText);

        if (!Number.isInteger(step) || step < 1) {
            return null;
        }

        let lo: number | null;
        let hi: number | null;

        if (range === '*' || range === '?') {
            lo = min;
            hi = max;
        } else if (range.includes('-')) {
            const [a, b, more] = range.split('-');

            if (more !== undefined) {
                return null;
            }

            lo = value(a, names, offset);
            hi = value(b, names, offset);
        } else {
            lo = value(range, names, offset);
            // "5/15" runs from 5 to the end
            hi = stepText === undefined ? lo : max;
        }

        if (lo === null || hi === null || lo < min || hi > max || lo > hi) {
            return null;
        }

        for (let n = lo; n <= hi; n += step) {
            set[n] = true;
        }
    }

    return set;
}

export function parseCron(expression: string): Cron | null {
    const text = ALIASES[expression.trim().toLowerCase()] ?? expression.trim();
    const parts = text.split(/\s+/);

    if (parts.length !== 5 && parts.length !== 6) {
        return null;
    }

    const hasSeconds = parts.length === 6;
    const [sec, min, hour, dom, mon, dow] = hasSeconds ? parts : ['0', ...parts];
    const seconds = field(sec, 0, 59);
    const minutes = field(min, 0, 59);
    const hours = field(hour, 0, 23);
    const days = field(dom, 1, 31);
    const months = field(mon, 1, 12, MONTHS, 1);
    // 7 is Sunday too
    const weekdays = field(dow.replace(/(^|[,-])7(?=$|[,/])/g, '$10'), 0, 6, WEEKDAYS, 0);

    if (!seconds || !minutes || !hours || !days || !months || !weekdays) {
        return null;
    }

    const open = (f: string) => f.startsWith('*') || f.startsWith('?');

    return { seconds, minutes, hours, days, months, weekdays, either: !open(dom) && !open(dow), hasSeconds };
}

const formats = new Map<string, Intl.DateTimeFormat>();

/** The zone's offset from UTC at `at`, in ms (Asia/Manila: +8 h). A zone the browser doesn't know reads as UTC. */
export function zoneOffset(zone: string, at: number): number {
    let format = formats.get(zone);

    if (!format) {
        try {
            format = new Intl.DateTimeFormat('en-US', {
                timeZone: zone,
                hourCycle: 'h23',
                year: 'numeric',
                month: 'numeric',
                day: 'numeric',
                hour: 'numeric',
                minute: 'numeric',
                second: 'numeric',
            });
        } catch {
            return 0;
        }

        formats.set(zone, format);
    }

    const get: Record<string, number> = {};

    for (const p of format.formatToParts(new Date(at))) {
        get[p.type] = Number(p.value);
    }

    const wall = Date.UTC(get.year, get.month - 1, get.day, get.hour, get.minute, get.second);

    return wall - Math.floor(at / 1000) * 1000;
}

/**
 * Every time the cron matches in (from, to], in ms since the epoch, at most `limit` of them. Steps a minute at a time
 * (a second at a time when the cron has seconds); the zone's offset is read once per quarter hour, which is as fine as
 * zones change.
 */
export function occurrences(cron: Cron, zone: string, from: number, to: number, limit = 2000): number[] {
    const out: number[] = [];
    const stride = cron.hasSeconds ? 1000 : 60_000;
    const offsets = new Map<number, number>();
    const offsetAt = (at: number) => {
        const slot = Math.floor(at / 900_000);
        let off = offsets.get(slot);

        if (off === undefined) {
            off = zoneOffset(zone, at);
            offsets.set(slot, off);
        }

        return off;
    };

    for (let at = (Math.floor(from / stride) + 1) * stride; at <= to && out.length < limit; at += stride) {
        const wall = new Date(at + offsetAt(at));

        if (
            !cron.seconds[wall.getUTCSeconds()] ||
            !cron.minutes[wall.getUTCMinutes()] ||
            !cron.hours[wall.getUTCHours()] ||
            !cron.months[wall.getUTCMonth() + 1]
        ) {
            continue;
        }

        const day = cron.days[wall.getUTCDate()];
        const weekday = cron.weekdays[wall.getUTCDay()];

        if (cron.either ? day || weekday : day && weekday) {
            out.push(at);
        }
    }

    return out;
}
