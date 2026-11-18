/*
 * Variable groups (#29), the third tab of Secrets and variables: named sets of secrets and variables a pipeline links
 * with `groups: [name]` (like Azure DevOps Library). A group's values are the ordinary secrets and variables with
 * scope `group:<name>`, so opening a group shows the same page as any other scope (write-only secrets, Replace,
 * Delete); this file has the list, the New group / edit dialog, the group's header and its Delete.
 */
import type { ColumnDef } from '@tanstack/react-table';
import { FolderOpen, Layers, Pencil, Plus, Save, Trash2, Workflow, X } from 'lucide-react';
import { useState } from 'react';
import { DataTable } from '@/components/data-table';
import { fAgo, Unavailable } from '@/components/flow/flow-ui';
import type { Answer, Paged } from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { Link } from '@/components/link';
import { CopyLine, Field } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { GROUP_NAME } from '@/lib/actions';
import { router } from '@/lib/router';
import flow from '@/lib/routes';

export type Group = {
    name: string;
    description: string;
    secrets: number;
    variables: number;
    usedBy: string[];
    updatedAt?: string;
    updatedBy?: string;
};

/** "1 secret · 5 variables", or "Empty" */
export function contents(g: { secrets: number; variables: number }): string {
    const part = (n: number, one: string, many: string) => (n > 0 ? `${n} ${n === 1 ? one : many}` : '');

    return [part(g.secrets, 'secret', 'secrets'), part(g.variables, 'variable', 'variables')].filter(Boolean).join(' · ') || 'Empty';
}

/** The line a pipeline's YAML needs to read a group */
export const groupYaml = (name: string) => `groups: [${name}]`;

export const groupHref = (name: string) => flow.secrets.index.url({ query: { scope: `group:${name}` } });

/** Which pipelines read it, each a link to the pipeline */
export function UsedBy({ names }: { names: string[] }) {
    if (names.length === 0) {
        return <span className="text-sm text-muted-foreground">No pipeline yet</span>;
    }

    return (
        <span className="flex flex-wrap gap-x-3 gap-y-1 text-sm" onClick={(e) => e.stopPropagation()}>
            {names.map((n) => (
                <Link key={n} href={flow.pipelines.show.url({ name: n })} className="inline-flex items-center gap-1 text-primary hover:underline">
                    <Workflow className="size-3.5" /> {n}
                </Link>
            ))}
        </span>
    );
}

export function GroupsTable({
    groups,
    owner,
    reason,
    onEdit,
    onDelete,
    onNew,
}: {
    groups: Answer<Paged<Group>>;
    owner: boolean;
    reason: string | undefined;
    onEdit: (g: Group) => void;
    onDelete: (g: Group) => void;
    onNew: () => void;
}) {
    if (isError(groups)) {
        return <Unavailable answer={groups} />;
    }

    const buttons = (g: Group) => (
        <div className="flex flex-wrap gap-1.5" onClick={(e) => e.stopPropagation()}>
            <Button size="sm" variant="outline" asChild aria-label={`Open ${g.name}`}>
                <Link href={groupHref(g.name)}>
                    <FolderOpen className="size-4" /> Open
                </Link>
            </Button>
            <Button size="sm" variant="outline" disabled={!owner} title={reason} aria-label={`Edit ${g.name}`} onClick={() => onEdit(g)}>
                <Pencil className="size-4" /> Edit
            </Button>
            <Button
                size="sm"
                variant="outline"
                disabled={!owner}
                title={reason ?? (g.usedBy.length > 0 ? `Linked by ${g.usedBy.join(', ')}: unlink it there first` : undefined)}
                aria-label={`Delete ${g.name}`}
                onClick={() => onDelete(g)}
            >
                <Trash2 className="size-4" /> Delete
            </Button>
        </div>
    );
    const updated = (g: Group) => (
        <span className="text-xs text-muted-foreground">
            {g.updatedAt ? fAgo(g.updatedAt) : '—'}
            {g.updatedBy ? ` by ${g.updatedBy}` : ''}
        </span>
    );
    const columns: ColumnDef<Group>[] = [
        {
            id: 'name',
            header: 'Name',
            cell: ({ row: { original: g } }) => (
                <Link href={groupHref(g.name)} className="inline-flex items-center gap-1.5 font-mono text-sm font-medium text-primary hover:underline">
                    <Layers className="size-3.5" /> {g.name}
                </Link>
            ),
        },
        {
            id: 'description',
            header: 'Description',
            cell: ({ row: { original: g } }) => <span className="block max-w-sm truncate text-sm text-muted-foreground">{g.description || '—'}</span>,
        },
        { id: 'contents', header: 'Contents', cell: ({ row: { original: g } }) => <span className="text-sm">{contents(g)}</span> },
        { id: 'usedBy', header: 'Used by', cell: ({ row: { original: g } }) => <UsedBy names={g.usedBy} /> },
        { id: 'updated', header: 'Updated', cell: ({ row: { original: g } }) => updated(g) },
        { id: 'actions', header: '', cell: ({ row: { original: g } }) => buttons(g) },
    ];

    return (
        <DataTable
            page={groups}
            only={['groups']}
            columns={columns}
            getRowId={(g) => g.name}
            searchPlaceholder="Search groups…"
            noun={['group', 'groups']}
            testid="groups-table"
            empty={
                <div className="flex flex-col items-center gap-3 px-4 py-12 text-center text-sm text-muted-foreground" data-test="groups-empty">
                    <Layers className="size-8" />
                    <p className="font-medium text-foreground">No variable groups yet</p>
                    <p className="max-w-md">
                        A group is a named set of secrets and variables, like the mail settings, that any pipeline can use by naming it.
                    </p>
                    <Button disabled={!owner} title={reason} onClick={onNew}>
                        <Plus className="size-4" /> New group
                    </Button>
                </div>
            }
            renderCard={(g) => (
                <div className="flex flex-col gap-2 rounded-xl border bg-card p-3 text-sm">
                    <Link href={groupHref(g.name)} className="inline-flex items-center gap-1.5 font-mono font-medium text-primary hover:underline">
                        <Layers className="size-3.5" /> {g.name}
                    </Link>
                    {g.description && <p className="text-muted-foreground">{g.description}</p>}
                    <span>{contents(g)}</span>
                    <UsedBy names={g.usedBy} />
                    {updated(g)}
                    {buttons(g)}
                </div>
            )}
        />
    );
}

/** New group (a name and a description), or edit the description (the name never changes) */
export function GroupDialog({ edit, onClose }: { edit: { group: Group | null } | null; onClose: () => void }) {
    return (
        <Dialog open={edit !== null} onOpenChange={(o) => !o && onClose()}>
            <DialogContent>{edit && <GroupForm key={edit.group?.name ?? 'new'} group={edit.group} onClose={onClose} />}</DialogContent>
        </Dialog>
    );
}

function GroupForm({ group, onClose }: { group: Group | null; onClose: () => void }) {
    const isNew = group === null;
    const [name, setName] = useState(group?.name ?? '');
    const [description, setDescription] = useState(group?.description ?? '');
    const [busy, setBusy] = useState(false);
    const [errors, setErrors] = useState<Record<string, string>>({});

    const save = () => {
        if (isNew && !GROUP_NAME.test(name.trim())) {
            setErrors({ name: 'Use lower case letters, digits and -, starting with a letter, up to 64.' });

            return;
        }

        router.post(
            flow.secrets.groups.put.url(),
            { name, description },
            {
                preserveScroll: true,
                onStart: () => setBusy(true),
                onFinish: () => setBusy(false),
                onError: setErrors,
                onSuccess: onClose,
            },
        );
    };

    return (
        <form
            className="flex flex-col gap-4"
            onSubmit={(e) => {
                e.preventDefault();
                save();
            }}
        >
            <DialogHeader>
                <DialogTitle>{isNew ? 'New variable group' : `Edit ${group.name}`}</DialogTitle>
                <DialogDescription>
                    {isNew
                        ? 'A named set of secrets and variables. Add its values next, then link it from a pipeline.'
                        : 'The name can’t change, because pipelines link the group by name.'}
                </DialogDescription>
            </DialogHeader>
            <Field label="Name" htmlFor="vg-name" error={errors.name} hint={isNew ? 'Lower case letters, digits and -, e.g. smtp-hello.' : undefined}>
                <Input
                    id="vg-name"
                    value={name}
                    readOnly={!isNew}
                    autoComplete="off"
                    spellCheck={false}
                    className="font-mono"
                    placeholder="smtp-hello"
                    onChange={(e) => setName(e.target.value)}
                />
            </Field>
            <Field label="Description" htmlFor="vg-description" error={errors.description} hint="Optional. At most 500 characters.">
                <Textarea id="vg-description" value={description} rows={3} maxLength={500} onChange={(e) => setDescription(e.target.value)} />
            </Field>
            {errors.flow && (
                <p role="alert" className="text-sm font-medium text-red-600 dark:text-red-400">
                    {errors.flow}
                </p>
            )}
            <DialogFooter>
                <Button type="button" variant="outline" onClick={onClose}>
                    <X className="size-4" /> Cancel
                </Button>
                <Button type="submit" disabled={busy}>
                    <Save className="size-4" /> {busy ? 'Saving…' : isNew ? 'Create group' : 'Save'}
                </Button>
            </DialogFooter>
        </form>
    );
}

/** On a group's own page: what it is, where it is used, and the YAML line to link it */
export function GroupHeader({
    name,
    group,
    owner,
    reason,
    onEdit,
    onDelete,
}: {
    name: string;
    group: Answer<Group | null>;
    owner: boolean;
    reason: string | undefined;
    onEdit: (g: Group) => void;
    onDelete: (g: Group) => void;
}) {
    const found = group !== undefined && !isError(group) ? group : undefined;

    return (
        <section className="flex flex-col gap-3 rounded-xl border bg-card p-4" data-test="group-header" aria-label={`Variable group ${name}`}>
            <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="flex min-w-0 flex-col gap-1">
                    <h2 className="flex items-center gap-2 font-mono text-base font-semibold">
                        <Layers className="size-4" /> {name}
                    </h2>
                    {found?.description ? <p className="text-sm text-muted-foreground">{found.description}</p> : null}
                </div>
                <div className="flex flex-wrap gap-1.5">
                    <Button size="sm" variant="outline" asChild>
                        <Link href={flow.secrets.index.url({ query: { tab: 'groups' } })}>
                            <Layers className="size-4" /> All groups
                        </Link>
                    </Button>
                    <Button size="sm" variant="outline" disabled={!owner || !found} title={reason} onClick={() => found && onEdit(found)}>
                        <Pencil className="size-4" /> Edit
                    </Button>
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={!owner || !found}
                        title={reason ?? (found && found.usedBy.length > 0 ? `Linked by ${found.usedBy.join(', ')}: unlink it there first` : undefined)}
                        onClick={() => found && onDelete(found)}
                    >
                        <Trash2 className="size-4" /> Delete group
                    </Button>
                </div>
            </div>
            {group === undefined ? (
                <p className="text-sm text-muted-foreground">Loading the group…</p>
            ) : isError(group) ? (
                <Unavailable answer={group} />
            ) : group === null ? (
                <p className="text-sm text-amber-700 dark:text-amber-400" data-test="group-missing">
                    This group doesn’t exist (any more). Values saved under it are still listed below.
                </p>
            ) : (
                <div className="flex flex-col gap-1 text-sm">
                    <span className="text-xs font-medium text-muted-foreground">Used by</span>
                    <UsedBy names={group.usedBy} />
                </div>
            )}
            <CopyLine label="Link it in a pipeline’s YAML" text={groupYaml(name)} />
        </section>
    );
}
