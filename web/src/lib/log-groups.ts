/*
 * A job's log uses GitHub's markers: every `::group::<name>` ... `::endgroup::` is a step of the job. This reads a log
 * (stored, or a live tail that grows line by line) into plain text and groups, in order.
 */

export type LogGroup = {
    type: 'group';
    name: string;
    /** the group's lines, without the closing duration line */
    body: string;
    /** `::endgroup::` was seen */
    closed: boolean;
    /** "1.2 s" when the last line was `› done in 1.2 s` */
    duration: string | null;
};

export type LogText = { type: 'text'; text: string };
export type LogPart = LogText | LogGroup;

const DONE = /^› done in (\d+(?:\.\d+)?) ?(ms|s|min)$/;

/** Splits a log into the lines outside any group and the groups. A stray `::endgroup::` (the tail cut its opener) is dropped. */
export function parseGroups(text: string | null | undefined): LogPart[] {
    const parts: LogPart[] = [];
    let plain: string[] = [];
    let open: { name: string; lines: string[] } | null = null;

    const flushPlain = () => {
        if (plain.length > 0) {
            parts.push({ type: 'text', text: plain.join('\n') });
            plain = [];
        }
    };
    const close = (closed: boolean) => {
        if (!open) {
            return;
        }

        const lines = [...open.lines];
        let duration: string | null = null;

        // the duration line is the group's last non-empty line
        let i = lines.length - 1;

        while (i >= 0 && lines[i].trim() === '') {
            i--;
        }

        const m = i >= 0 ? DONE.exec(lines[i].trim()) : null;

        if (m) {
            duration = `${m[1]} ${m[2]}`;
            lines.splice(i, 1);
        }

        parts.push({
            type: 'group',
            name: open.name,
            body: lines.join('\n').replace(/^\n+|\n+$/g, ''),
            closed,
            duration,
        });
        open = null;
    };

    const all = (text ?? '').split('\n');
    // a log that ends with a newline has an empty last piece: it is not a line
    const lines = all.at(-1) === '' ? all.slice(0, -1) : all;

    for (const raw of lines) {
        const line = raw.replace(/\r$/, '');

        if (line.startsWith('::group::')) {
            // a group that opens inside another one ends the first (GitHub does not nest them)
            close(true);
            flushPlain();
            open = { name: line.slice('::group::'.length).trim() || 'Step', lines: [] };
        } else if (line.trim() === '::endgroup::') {
            close(true);
        } else if (open) {
            open.lines.push(line);
        } else {
            plain.push(line);
        }
    }

    close(false);
    flushPlain();

    return parts;
}
