import { useRef } from 'react';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';

const LINE = 24;

/** The line numbers in a validation message: "line 12: step deploy needs unknown step bild" → 12 */
export function errorLineNumbers(errors: string[]): number[] {
    return errors.flatMap((e) => {
        const m = /^line (\d+)/i.exec(e);

        return m ? [Number(m[1])] : [];
    });
}

/**
 * The online YAML editor: a monospace textarea with a line-number gutter that scrolls with it. Lines the validator
 * named are red. No code-editor library (none is installed); read only for anyone but the owner.
 */
export function YamlEditor({
    value,
    onChange,
    readOnly = false,
    errorLines = [],
    rows = 22,
    label = 'Pipeline YAML',
}: {
    value: string;
    onChange: (yaml: string) => void;
    readOnly?: boolean;
    errorLines?: number[];
    rows?: number;
    label?: string;
}) {
    const gutter = useRef<HTMLDivElement>(null);
    const lines = value.split('\n').length;
    const height = rows * LINE + 16;

    return (
        <div
            className="flex overflow-hidden rounded-xl border bg-background font-mono text-sm focus-within:ring-[3px] focus-within:ring-ring/40"
            data-test="yaml-editor"
        >
            <div
                ref={gutter}
                aria-hidden
                className="shrink-0 overflow-hidden bg-muted/60 px-3 py-2 text-right text-xs leading-6 text-muted-foreground tabular-nums select-none"
                style={{ height, minWidth: '3rem' }}
            >
                {Array.from({ length: lines }, (_, i) => (
                    <div
                        key={i}
                        className={cn(
                            errorLines.includes(i + 1) &&
                                'rounded bg-red-600/15 font-bold text-red-600',
                        )}
                    >
                        {i + 1}
                    </div>
                ))}
            </div>
            <Textarea
                aria-label={label}
                value={value}
                readOnly={readOnly}
                onChange={(e) => onChange(e.target.value)}
                onScroll={(e) => {
                    if (gutter.current) {
                        gutter.current.scrollTop = e.currentTarget.scrollTop;
                    }
                }}
                wrap="off"
                spellCheck={false}
                autoCapitalize="off"
                autoCorrect="off"
                className="field-sizing-fixed min-h-0 flex-1 resize-none overflow-auto rounded-none border-0 bg-transparent py-2 font-mono text-sm leading-6 whitespace-pre shadow-none focus-visible:ring-0 md:text-sm"
                style={{ height }}
            />
        </div>
    );
}
