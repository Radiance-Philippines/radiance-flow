import { Play } from 'lucide-react';
import { useState } from 'react';
import type { ParamSpec } from '@/components/flow/types';
import { Field } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';

/** Why a value is not good for its parameter (the same checks Flow makes), or null */
export function paramProblem(p: ParamSpec, value: string): string | null {
    const type = p.type || 'string';

    if (p.required && value.trim() === '') {
        return 'Required.';
    }

    if (value === '') {
        return null;
    }

    if (type === 'int' && !/^-?\d+$/.test(value)) {
        return 'A whole number, like 10.';
    }

    if (type === 'bool' && !['true', 'false'].includes(value)) {
        return 'Yes or no.';
    }

    if (type === 'choice' && !(p.choices ?? []).includes(value)) {
        return `One of: ${(p.choices ?? []).join(', ')}.`;
    }

    if (type === 'string' && p.pattern) {
        try {
            if (!new RegExp(p.pattern).test(value)) {
                return `Must match ${p.pattern}`;
            }
        } catch {
            return null;
        }
    }

    return null;
}

/** The parameters form of a pipeline, built from its ParamSpec list: string, int, bool, choice, with validation */
export function RunForm({
    params,
    owner,
    busy,
    onRun,
}: {
    params: ParamSpec[];
    owner: boolean;
    busy: boolean;
    onRun: (values: Record<string, string>) => void;
}) {
    const [values, setValues] = useState<Record<string, string>>(() =>
        Object.fromEntries(params.map((p) => [p.name, p.default ?? ''])),
    );
    const [shown, setShown] = useState(false);
    const problems = Object.fromEntries(
        params.map((p) => [p.name, paramProblem(p, values[p.name] ?? '')]),
    );
    const invalid = Object.values(problems).some((e) => e !== null);
    const set = (name: string, v: string) =>
        setValues((cur) => ({ ...cur, [name]: v }));

    return (
        <form
            className="flex max-w-2xl flex-col gap-4"
            onSubmit={(e) => {
                e.preventDefault();
                setShown(true);

                if (!invalid) {
                    onRun(values);
                }
            }}
        >
            {params.length === 0 && (
                <p className="text-sm text-muted-foreground">
                    This pipeline takes no parameters.
                </p>
            )}
            {params.map((p) => {
                const type = p.type || 'string';
                const error = shown
                    ? (problems[p.name] ?? undefined)
                    : undefined;
                const label = `${p.name}${p.required ? ' *' : ''}`;

                return (
                    <Field
                        key={p.name}
                        label={label}
                        htmlFor={`rp-${p.name}`}
                        hint={p.description}
                        error={error}
                    >
                        {type === 'bool' ? (
                            <label className="flex items-center gap-2 text-sm">
                                <Switch
                                    id={`rp-${p.name}`}
                                    checked={values[p.name] === 'true'}
                                    onCheckedChange={(v) =>
                                        set(p.name, v ? 'true' : 'false')
                                    }
                                />
                                {values[p.name] === 'true' ? 'Yes' : 'No'}
                            </label>
                        ) : type === 'choice' ? (
                            <Select
                                value={values[p.name] ?? ''}
                                onValueChange={(v) => set(p.name, v)}
                            >
                                <SelectTrigger
                                    id={`rp-${p.name}`}
                                    className="w-full"
                                >
                                    <SelectValue placeholder="Choose…" />
                                </SelectTrigger>
                                <SelectContent>
                                    {(p.choices ?? []).map((c) => (
                                        <SelectItem key={c} value={c}>
                                            {c}
                                        </SelectItem>
                                    ))}
                                </SelectContent>
                            </Select>
                        ) : (
                            <Input
                                id={`rp-${p.name}`}
                                inputMode={
                                    type === 'int' ? 'numeric' : undefined
                                }
                                value={values[p.name] ?? ''}
                                onChange={(e) => set(p.name, e.target.value)}
                                aria-invalid={error ? true : undefined}
                            />
                        )}
                    </Field>
                );
            })}
            <Button
                type="submit"
                className="self-start"
                disabled={!owner || busy}
                title={owner ? undefined : OWNER_ONLY_REASON}
            >
                <Play className="size-4" /> {busy ? 'Starting…' : 'Run'}
            </Button>
        </form>
    );
}
