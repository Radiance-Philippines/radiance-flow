/*
 * Pipelines/Validate answers a list of texts: "line 12: step `deploy` needs unknown step `bild`". The canvas wants
 * them on the nodes they are about: by the step the message names, else by the step whose lines hold the line number.
 * What belongs to no step (the name, params, a YAML syntax error) is kept apart and shown above the canvas.
 */
import { stepLines } from './yaml-graph';

export type MappedErrors = {
    byStep: Record<string, string[]>;
    general: string[];
};

const NAMED = /step `([^`]+)`/;
const CYCLE = /steps form a cycle: (.+)$/;
const LINE = /^line (\d+):\s*/i;

export function mapErrors(yaml: string, errors: string[]): MappedErrors {
    const lines = stepLines(yaml);
    const ids = Object.keys(lines);
    const out: MappedErrors = { byStep: {}, general: [] };
    const put = (id: string, e: string) => {
        const have = (out.byStep[id] ??= []);

        if (!have.includes(e)) {
            have.push(e);
        }
    };

    for (const e of errors) {
        const cycle = CYCLE.exec(e);

        if (cycle) {
            const members = cycle[1]
                .split(/\s*->\s*/)
                .filter((i) => ids.includes(i));

            if (members.length > 0) {
                members.forEach((id) => put(id, e));

                continue;
            }
        }

        const named = NAMED.exec(e)?.[1];

        if (named && ids.includes(named)) {
            put(named, e);

            continue;
        }

        const n = LINE.exec(e)?.[1];
        const at =
            n === undefined
                ? undefined
                : ids.find(
                      (id) =>
                          lines[id].from <= Number(n) &&
                          Number(n) <= lines[id].to,
                  );

        if (at) {
            put(at, e);
        } else {
            out.general.push(e);
        }
    }

    return out;
}

/** "line 12: step `a` …" → "step `a` …": the line number means nothing on a node */
export const withoutLine = (e: string): string => e.replace(LINE, '');
