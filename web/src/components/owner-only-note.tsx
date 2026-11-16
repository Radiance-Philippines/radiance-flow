import { Lock } from 'lucide-react';
import { useIsOwner } from '@/hooks/use-is-owner';

/** For everyone but the owner: says in plain words why this page's owner-only controls are switched off */
export function OwnerOnlyNote({ what }: { what: string }) {
    const isOwner = useIsOwner();

    if (isOwner) {
        return null;
    }

    return (
        <p
            className="flex items-center gap-2 rounded-lg border bg-muted/50 px-3 py-2 text-sm text-muted-foreground"
            data-test="owner-only-note"
        >
            <Lock className="size-4 shrink-0" />
            Only the owner can {what}. You can look, but these buttons are off.
        </p>
    );
}
