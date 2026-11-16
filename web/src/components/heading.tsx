export default function Heading({
    title,
    description,
    variant = 'default',
    as: Tag,
}: {
    title: string;
    description?: string;
    variant?: 'default' | 'small';
    /** The heading level. A page's title (`default`) is its h1; `small` is a section's h2. */
    as?: 'h1' | 'h2' | 'h3';
}) {
    const Level = Tag ?? (variant === 'small' ? 'h2' : 'h1');

    return (
        <header className={variant === 'small' ? '' : 'mb-8 space-y-0.5'}>
            <Level
                className={
                    variant === 'small'
                        ? 'mb-0.5 text-base font-medium'
                        : 'text-xl font-semibold tracking-tight'
                }
            >
                {title}
            </Level>
            {description && (
                <p className="text-sm text-muted-foreground">{description}</p>
            )}
        </header>
    );
}
