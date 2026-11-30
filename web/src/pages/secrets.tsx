import type { ColumnDef } from '@tanstack/react-table';
import {
    Braces,
    Building2,
    Check,
    Copy,
    GitBranch,
    Info,
    KeyRound,
    Layers,
    Lock,
    PackageOpen,
    Pencil,
    Plus,
    RefreshCw,
    Save,
    Trash2,
    Workflow,
    X,
} from 'lucide-react';
import { useState } from 'react';
import { DataTable } from '@/components/data-table';
import { ConfirmDialog, fAgo, FlowShell, Unavailable, useOwner } from '@/components/flow/flow-ui';
import type { Answer, Paged } from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { Callout, Field } from '@/components/network-ui';
import { Pills } from '@/components/pills';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Skeleton } from '@/components/ui/skeleton';
import { Textarea } from '@/components/ui/textarea';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { SECRET_NAME } from '@/lib/actions';
import { router } from '@/lib/router';
import flow from '@/lib/routes';
import { GroupDialog, GroupHeader, GroupsTable, type Group } from '@/pages/secrets-groups';

type Secret = { scope: string; name: string; updatedAt?: string; updatedBy?: string };
type Variable = Secret & { value?: string };
type Scopes = { pipelines: { name: string; repo: string }[]; saved?: ScopeEntry[]; storeReady: boolean };
type Kind = 'secret' | 'variable';
/** What the dialog is for: a new one, or a replacement (the name is fixed, the value starts empty for a secret) */
type Edit = { kind: Kind; name: string; value: string; isNew: boolean };

const ORG = 'org';

/** Where a name lives, in words */
export function scopeLabel(scope: string): string {
    return scope === ORG
        ? 'Organisation'
        : scope.startsWith('repo:')
          ? `Repository ${scope.slice(5)}`
          : scope.startsWith('pipeline:')
            ? `Pipeline ${scope.slice(9)}`
            : scope.startsWith('group:')
              ? `Variable group ${scope.slice(6)}`
              : scope;
}

/**
 * A secret's path, the address apps read it at (`GET /v1/secrets/<path>`, radiance-flow#41): `org/NAME`,
 * `group/<group>/NAME`, `repo/<owner>/<repo>/NAME` or `pipeline/<name>/NAME`.
 */
export function secretPath(scope: string, name: string): string {
    const i = scope.indexOf(':');

    return `${i < 0 ? scope : `${scope.slice(0, i)}/${scope.slice(i + 1)}`}/${name}`;
}

/** The path in code type with a copy button; it carries no value */
function PathCell({ path }: { path: string }) {
    const [done, setDone] = useState(false);

    return (
        <span className="inline-flex max-w-full items-center gap-1.5" onClick={(e) => e.stopPropagation()}>
            <code className="min-w-0 truncate rounded bg-muted px-1.5 py-0.5 font-mono text-xs" data-test="secret-path">
                {path}
            </code>
            <Button
                type="button"
                size="sm"
                variant="outline"
                aria-label={`Copy path ${path}`}
                onClick={() =>
                    navigator.clipboard.writeText(path).then(() => {
                        setDone(true);
                        setTimeout(() => setDone(false), 2000);
                    })
                }
            >
                {done ? <Check className="size-4" /> : <Copy className="size-4" />}
                {done ? 'Copied' : 'Copy path'}
            </Button>
        </span>
    );
}

/** One line of the picker: a scope, what is saved in it, and whether its pipeline or repository is still there */
export type ScopeEntry = { scope: string; secrets: number; variables: number; exists: boolean };

/** "1 secret · 5 variables"; empty when nothing is saved there */
export function countsText(e: { secrets: number; variables: number }): string {
    const part = (n: number, one: string, many: string) => (n > 0 ? `${n} ${n === 1 ? one : many}` : '');

    return [part(e.secrets, 'secret', 'secrets'), part(e.variables, 'variable', 'variables')].filter(Boolean).join(' · ');
}

/**
 * What the picker lists: the organisation, then the repositories, then the pipelines. A pipeline or repository Flow
 * knows is always offered; so is every scope that has saved values, even when its pipeline or repository is gone or
 * not created yet (flagged `exists: false`), so nothing saved is ever hidden (#36).
 */
export function pickerEntries(scopes: Scopes | undefined, scope: string) {
    const saved = new Map((scopes?.saved ?? []).map((s) => [s.scope, s]));
    const livePipes = new Set((scopes?.pipelines ?? []).map((p) => `pipeline:${p.name}`));
    const liveRepos = new Set((scopes?.pipelines ?? []).map((p) => p.repo.toLowerCase()).filter(Boolean).map((r) => `repo:${r}`));
    const entry = (s: string, live: boolean): ScopeEntry => {
        const c = saved.get(s);

        return { scope: s, secrets: c?.secrets ?? 0, variables: c?.variables ?? 0, exists: live || c?.exists === true };
    };
    const repoScopes = new Set(liveRepos);
    const pipeScopes = new Set(livePipes);
    const groupScopes = new Set<string>();

    for (const s of saved.keys()) {
        if (s.startsWith('repo:')) {
            repoScopes.add(s);
        } else if (s.startsWith('pipeline:')) {
            pipeScopes.add(s);
        } else if (s.startsWith('group:')) {
            groupScopes.add(s);
        }
    }

    // a scope that came from the address but is neither known nor saved is still offered, so the picker never lies
    const known = scope === ORG || repoScopes.has(scope) || pipeScopes.has(scope) || groupScopes.has(scope);

    return {
        org: entry(ORG, true),
        repos: [...repoScopes].sort().map((s) => entry(s, liveRepos.has(s))),
        pipes: [...pipeScopes].sort().map((s) => entry(s, livePipes.has(s))),
        // a variable group is "there" when Flow lists it; its entry says so through `exists`
        groups: [...groupScopes].sort().map((s) => entry(s, false)),
        extra: known ? [] : [scope],
    };
}

function ScopeBody({ e, icon: Icon, label }: { e: ScopeEntry; icon: typeof Building2; label: string }) {
    const counts = countsText(e);

    return (
        /* phone: the name on one line, the counts and the note on a second line (and only the name in the closed picker) */
        <span className="flex min-w-0 flex-col sm:flex-row sm:items-center sm:gap-2">
            <span className="flex min-w-0 items-center gap-2">
                <Icon className="size-4 shrink-0" /> <span className="shrink-0">{label}</span>
            </span>
            {(counts !== '' || !e.exists) && (
                <span className="flex min-w-0 flex-wrap gap-x-2 pl-6 sm:flex-nowrap sm:pl-0 [[data-slot=select-value]_&]:max-sm:hidden">
                    {counts !== '' && <span className="text-xs text-muted-foreground sm:truncate">{counts}</span>}
                    {!e.exists && <span className="text-xs text-amber-700 sm:truncate dark:text-amber-400">not created yet / removed</span>}
                </span>
            )}
        </span>
    );
}

function ScopeItem({ e, icon, label }: { e: ScopeEntry; icon: typeof Building2; label: string }) {
    return (
        <SelectItem value={e.scope} label={label} data-test={`scope-${e.scope}`}>
            <ScopeBody e={e} icon={icon} label={label} />
        </SelectItem>
    );
}

function ScopePicker({ scope, scopes }: { scope: string; scopes: Scopes | undefined }) {
    const { org, repos, pipes, groups, extra } = pickerEntries(scopes, scope);
    // the closed picker shows the chosen item's own rich content, as the Radix select did
    const shown: [ScopeEntry, typeof Building2, string][] = [
        [org, Building2, 'Organisation'],
        ...repos.map((e): [ScopeEntry, typeof Building2, string] => [e, GitBranch, e.scope.slice(5)]),
        ...pipes.map((e): [ScopeEntry, typeof Building2, string] => [e, Workflow, e.scope.slice(9)]),
        ...groups.map((e): [ScopeEntry, typeof Building2, string] => [e, Layers, e.scope.slice(6)]),
    ];
    const hit = shown.find(([e]) => e.scope === scope);
    const current = hit ? <ScopeBody e={hit[0]} icon={hit[1]} label={hit[2]} /> : scopeLabel(scope);

    return (
        <Field label="Scope" htmlFor="sv-scope" hint="Pipeline wins over repository, repository over its variable groups, groups over organisation.">
            <Select
                value={scope}
                onValueChange={(v) =>
                    router.get(flow.secrets.index.url({ query: { scope: v === ORG ? null : v } }), {}, { preserveScroll: true })
                }
            >
                <SelectTrigger id="sv-scope" className="w-full sm:w-96" data-test="scope-picker">
                    <SelectValue>{current}</SelectValue>
                </SelectTrigger>
                <SelectContent align="start" className="max-w-[calc(100vw-2rem)]">
                    <SelectGroup>
                        <SelectLabel>Everything</SelectLabel>
                        <ScopeItem e={org} icon={Building2} label="Organisation" />
                    </SelectGroup>
                    {repos.length > 0 && (
                        <SelectGroup>
                            <SelectLabel>Repository</SelectLabel>
                            {repos.map((e) => (
                                <ScopeItem key={e.scope} e={e} icon={GitBranch} label={e.scope.slice(5)} />
                            ))}
                        </SelectGroup>
                    )}
                    {pipes.length > 0 && (
                        <SelectGroup>
                            <SelectLabel>Pipeline</SelectLabel>
                            {pipes.map((e) => (
                                <ScopeItem key={e.scope} e={e} icon={Workflow} label={e.scope.slice(9)} />
                            ))}
                        </SelectGroup>
                    )}
                    {groups.length > 0 && (
                        <SelectGroup>
                            <SelectLabel>Variable group</SelectLabel>
                            {groups.map((e) => (
                                <ScopeItem key={e.scope} e={e} icon={Layers} label={e.scope.slice(6)} />
                            ))}
                        </SelectGroup>
                    )}
                    {extra.map((s) => (
                        <SelectItem key={s} value={s}>
                            {scopeLabel(s)}
                        </SelectItem>
                    ))}
                </SelectContent>
            </Select>
        </Field>
    );
}

/** New or replace: a secret's value is a password field and is never prefilled; a variable's value is shown */
function EditDialog({ edit, scope, onClose }: { edit: Edit | null; scope: string; onClose: () => void }) {
    return (
        <Dialog open={edit !== null} onOpenChange={(o) => !o && onClose()}>
            <DialogContent>{edit && <EditForm key={`${edit.kind}-${edit.name}-${edit.isNew}`} edit={edit} scope={scope} onClose={onClose} />}</DialogContent>
        </Dialog>
    );
}

function EditForm({ edit, scope, onClose }: { edit: Edit; scope: string; onClose: () => void }) {
    const secret = edit.kind === 'secret';
    const [name, setName] = useState(edit.name);
    const [value, setValue] = useState(edit.value);
    const [busy, setBusy] = useState(false);
    const [errors, setErrors] = useState<Record<string, string>>({});
    const noun = secret ? 'secret' : 'variable';
    const problem =
        edit.isNew && !SECRET_NAME.test(name.trim())
            ? 'Use letters, digits and _ (not starting with a digit), up to 64.'
            : secret && value === ''
              ? 'A secret needs a value.'
              : null;

    const save = () => {
        if (problem) {
            setErrors(edit.isNew && !SECRET_NAME.test(name.trim()) ? { name: problem } : { value: problem });

            return;
        }

        router.post(
            (secret ? flow.secrets.put : flow.secrets.variables.put).url(),
            { scope, name, value },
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
                <DialogTitle>{edit.isNew ? `New ${noun}` : secret ? `Replace ${edit.name}` : `Edit ${edit.name}`}</DialogTitle>
                <DialogDescription>
                    {scopeLabel(scope)}.{' '}
                    {secret
                        ? 'Flow keeps the value encrypted and can’t show it again.'
                        : 'A variable is not secret: its value is shown and is not hidden in logs.'}
                </DialogDescription>
            </DialogHeader>
            <Field
                label="Name"
                htmlFor="sv-name"
                error={errors.name}
                hint={edit.isNew ? 'Used as ${{ ' + (secret ? 'secrets' : 'vars') + '.NAME }}. Capital letters, digits and _.' : undefined}
            >
                <Input
                    id="sv-name"
                    value={name}
                    readOnly={!edit.isNew}
                    autoComplete="off"
                    autoCapitalize="characters"
                    spellCheck={false}
                    className="font-mono"
                    placeholder={secret ? 'DEPLOY_TOKEN' : 'REGION'}
                    onChange={(e) => setName(e.target.value)}
                />
            </Field>
            <Field label="Value" htmlFor="sv-value" error={errors.value}>
                {secret ? (
                    <Input
                        id="sv-value"
                        type="password"
                        value={value}
                        autoComplete="new-password"
                        spellCheck={false}
                        data-test="secret-value"
                        onChange={(e) => setValue(e.target.value)}
                    />
                ) : (
                    <Textarea
                        id="sv-value"
                        value={value}
                        rows={3}
                        spellCheck={false}
                        className="font-mono"
                        onChange={(e) => setValue(e.target.value)}
                    />
                )}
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
                    <Save className="size-4" /> {busy ? 'Saving…' : edit.isNew ? `Save ${noun}` : 'Save'}
                </Button>
            </DialogFooter>
        </form>
    );
}

type Props = {
    scope: string;
    tab: 'secrets' | 'variables' | 'groups';
    secrets?: Answer<Paged<Secret>>;
    variables?: Answer<Paged<Variable>>;
    scopes?: Answer<Scopes>;
    /** the Variable groups tab (`?tab=groups`) */
    groups?: Answer<Paged<Group>> | null;
    /** a group's own page (`?scope=group:<name>`): undefined while loading, null when there is no such group */
    group?: Answer<Group | null>;
};

export default function FlowSecrets({ scope, tab: initial, secrets, variables, scopes, groups, group }: Props) {
    const owner = useOwner();
    const reason = owner ? undefined : OWNER_ONLY_REASON;
    const onGroups = initial === 'groups';
    const groupName = scope.startsWith('group:') ? scope.slice(6) : null;
    const [kind, setKind] = useState<'secrets' | 'variables'>(initial === 'variables' ? 'variables' : 'secrets');
    const tab = onGroups ? 'groups' : kind;
    const [edit, setEdit] = useState<Edit | null>(null);
    const [drop, setDrop] = useState<{ kind: Kind; name: string } | null>(null);
    const [groupEdit, setGroupEdit] = useState<{ group: Group | null } | null>(null);
    const [groupDrop, setGroupDrop] = useState<Group | null>(null);
    const known = scopes !== undefined && !isError(scopes) ? scopes : undefined;
    const ready = known?.storeReady !== false;
    const isSecrets = tab === 'secrets';
    // the groups tab has its own address, because its list is only asked for there
    const pick = (v: 'secrets' | 'variables' | 'groups') => {
        if (v === 'groups' || onGroups) {
            router.get(
                flow.secrets.index.url({ query: { scope: scope === ORG || v === 'groups' ? null : scope, tab: v === 'secrets' ? null : v } }),
                {},
                { preserveScroll: true },
            );
        }

        if (v !== 'groups') {
            setKind(v);
        }
    };

    const rowButtons = (kind: Kind, name: string, value = '') => (
        <div className="flex flex-wrap gap-1.5" onClick={(e) => e.stopPropagation()}>
            <Button
                size="sm"
                variant="outline"
                disabled={!owner || (kind === 'secret' && !ready)}
                title={reason}
                aria-label={`${kind === 'secret' ? 'Replace' : 'Edit'} ${name}`}
                onClick={() => setEdit({ kind, name, value, isNew: false })}
            >
                {kind === 'secret' ? <RefreshCw className="size-4" /> : <Pencil className="size-4" />}
                {kind === 'secret' ? 'Replace' : 'Edit'}
            </Button>
            <Button
                size="sm"
                variant="outline"
                disabled={!owner}
                title={reason}
                aria-label={`Delete ${name}`}
                onClick={() => setDrop({ kind, name })}
            >
                <Trash2 className="size-4" /> Delete
            </Button>
        </div>
    );

    const updated = (r: Secret) => (
        <span className="text-xs text-muted-foreground">
            {r.updatedAt ? fAgo(r.updatedAt) : '—'}
            {r.updatedBy ? ` by ${r.updatedBy}` : ''}
        </span>
    );

    const secretColumns: ColumnDef<Secret>[] = [
        { id: 'name', header: 'Name', cell: ({ row: { original: r } }) => <span className="font-mono text-sm font-medium">{r.name}</span> },
        {
            id: 'value',
            header: 'Value',
            cell: () => (
                <span className="inline-flex items-center gap-1.5 text-sm text-muted-foreground">
                    <Lock className="size-3.5" /> Hidden, write-only
                </span>
            ),
        },
        {
            id: 'path',
            header: 'Path',
            cell: ({ row: { original: r } }) => <PathCell path={secretPath(r.scope || scope, r.name)} />,
        },
        { id: 'updated', header: 'Updated', cell: ({ row: { original: r } }) => updated(r) },
        { id: 'actions', header: '', cell: ({ row: { original: r } }) => rowButtons('secret', r.name) },
    ];

    const variableColumns: ColumnDef<Variable>[] = [
        { id: 'name', header: 'Name', cell: ({ row: { original: r } }) => <span className="font-mono text-sm font-medium">{r.name}</span> },
        {
            id: 'value',
            header: 'Value',
            cell: ({ row: { original: r } }) => <code className="block max-w-md truncate font-mono text-xs">{r.value || '—'}</code>,
        },
        { id: 'updated', header: 'Updated', cell: ({ row: { original: r } }) => updated(r) },
        { id: 'actions', header: '', cell: ({ row: { original: r } }) => rowButtons('variable', r.name, r.value ?? '') },
    ];

    const emptyBox = (title: string, text: string) => (
        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
            <PackageOpen className="size-8" />
            <p className="font-medium text-foreground">{title}</p>
            <p>{text}</p>
        </div>
    );

    return (
        <FlowShell
            title="Secrets and variables"
            description="The passwords, tokens and settings your pipelines can use. Secrets are encrypted and can’t be read back; variables are plain text."
            ownerWhat="change secrets and variables"
            waiting={onGroups ? groups === undefined : secrets === undefined}
            actions={
                onGroups ? (
                    <Button disabled={!owner} title={reason} onClick={() => setGroupEdit({ group: null })}>
                        <Plus className="size-4" /> New group
                    </Button>
                ) : isSecrets ? (
                    <Button
                        disabled={!owner || !ready}
                        title={reason}
                        onClick={() => setEdit({ kind: 'secret', name: '', value: '', isNew: true })}
                    >
                        <Plus className="size-4" /> New secret
                    </Button>
                ) : (
                    <Button disabled={!owner} title={reason} onClick={() => setEdit({ kind: 'variable', name: '', value: '', isNew: true })}>
                        <Plus className="size-4" /> New variable
                    </Button>
                )
            }
        >
            <details className="text-xs text-muted-foreground" data-test="how-to-use">
                <summary className="flex cursor-pointer items-center gap-2">
                    <Info className="size-3.5 shrink-0" /> Using these in a pipeline
                </summary>
                <p className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span>Write them in a pipeline as</span>
                    <code className="rounded bg-muted px-1">{'${{ secrets.NAME }}'}</code>
                    <span>and</span>
                    <code className="rounded bg-muted px-1">{'${{ vars.NAME }}'}</code>
                    {onGroups && (
                        <>
                            <span>after linking a group with</span>
                            <code className="rounded bg-muted px-1">groups: [name]</code>
                        </>
                    )}
                </p>
                <p className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1" data-test="read-by-path">
                    <span>An app reads a secret at its path (see the Path column) with a token that has the scope</span>
                    <code className="rounded bg-muted px-1">secret.get:&lt;path&gt;</code>
                    <span>(answered on the mesh and the local socket only).</span>
                </p>
            </details>
            {!ready && (
                <Callout tone="warn" icon={KeyRound} title="Secrets can’t be saved yet">
                    <p data-test="no-key">
                        Secrets can’t be saved until Flow’s encryption key is set up. Radiance does this once on the server.
                        Variables work in the meantime.
                    </p>
                    <details className="text-xs">
                        <summary className="cursor-pointer">Technical details</summary>
                        <p className="mt-1">
                            Run<code className="mx-1 rounded bg-muted px-1">radiance-flow secrets-key new</code>
                            and set <code className="mx-1 rounded bg-muted px-1">[secrets_store] key_file</code> in flow.toml.
                        </p>
                    </details>
                </Callout>
            )}
            {onGroups ? null : scopes === undefined ? (
                <Skeleton className="h-16 w-full sm:w-96" />
            ) : isError(scopes) ? (
                <Unavailable answer={scopes} />
            ) : (
                <ScopePicker scope={scope} scopes={known} />
            )}
            {groupName !== null && !onGroups && (
                <GroupHeader
                    name={groupName}
                    group={group}
                    owner={owner}
                    reason={reason}
                    onEdit={(g) => setGroupEdit({ group: g })}
                    onDelete={setGroupDrop}
                />
            )}
            <Pills
                id="flow-secrets-tab"
                label="Kind"
                value={tab}
                onChange={pick}
                items={[
                    { value: 'secrets', title: 'Secrets', icon: KeyRound },
                    { value: 'variables', title: 'Variables', icon: Braces },
                    ...(groupName === null ? [{ value: 'groups' as const, title: 'Variable groups', icon: Layers }] : []),
                ]}
            />
            {onGroups ? (
                <GroupsTable
                    groups={groups ?? undefined}
                    owner={owner}
                    reason={reason}
                    onEdit={(g) => setGroupEdit({ group: g })}
                    onDelete={setGroupDrop}
                    onNew={() => setGroupEdit({ group: null })}
                />
            ) : isSecrets ? (
                isError(secrets) ? (
                    <Unavailable answer={secrets} />
                ) : (
                    <DataTable
                        page={secrets}
                        only={['secrets']}
                        columns={secretColumns}
                        getRowId={(r) => r.name}
                        searchPlaceholder="Search secrets…"
                        noun={['secret', 'secrets']}
                        empty={emptyBox('No secrets here', `Nothing saved for ${scopeLabel(scope).toLowerCase()}. Press New secret to add one.`)}
                        renderCard={(r) => (
                            <div className="flex flex-col gap-2 rounded-xl border bg-card p-3 text-sm">
                                <span className="font-mono font-medium">{r.name}</span>
                                <span className="inline-flex items-center gap-1.5 text-muted-foreground">
                                    <Lock className="size-3.5" /> Hidden, write-only
                                </span>
                                <PathCell path={secretPath(r.scope || scope, r.name)} />
                                {updated(r)}
                                {rowButtons('secret', r.name)}
                            </div>
                        )}
                    />
                )
            ) : isError(variables) ? (
                <Unavailable answer={variables} />
            ) : (
                <DataTable
                    page={variables}
                    only={['variables']}
                    columns={variableColumns}
                    getRowId={(r) => r.name}
                    searchPlaceholder="Search variables…"
                    noun={['variable', 'variables']}
                    empty={emptyBox('No variables here', `Nothing saved for ${scopeLabel(scope).toLowerCase()}. Press New variable to add one.`)}
                    renderCard={(r) => (
                        <div className="flex flex-col gap-2 rounded-xl border bg-card p-3 text-sm">
                            <span className="font-mono font-medium">{r.name}</span>
                            <code className="rounded bg-muted px-2 py-1 font-mono text-xs break-all">{r.value || '—'}</code>
                            {updated(r)}
                            {rowButtons('variable', r.name, r.value ?? '')}
                        </div>
                    )}
                />
            )}
            <EditDialog edit={edit} scope={scope} onClose={() => setEdit(null)} />
            <ConfirmDialog
                open={drop !== null}
                onOpenChange={(o) => !o && setDrop(null)}
                title={`Delete ${drop?.name}?`}
                confirm="Delete"
                icon={<Trash2 className="size-4" />}
                onConfirm={() =>
                    drop &&
                    router.post(
                        (drop.kind === 'secret' ? flow.secrets.destroy : flow.secrets.variables.destroy).url(),
                        { scope, name: drop.name },
                        { preserveScroll: true },
                    )
                }
            >
                Pipelines that read it will fail with “unknown {drop?.kind}” until it is set again at another scope. This can’t be
                undone.
            </ConfirmDialog>
            <GroupDialog edit={groupEdit} onClose={() => setGroupEdit(null)} />
            <ConfirmDialog
                open={groupDrop !== null}
                onOpenChange={(o) => !o && setGroupDrop(null)}
                title={`Delete the group ${groupDrop?.name}?`}
                confirm="Delete group"
                icon={<Trash2 className="size-4" />}
                onConfirm={() =>
                    groupDrop &&
                    router.post(
                        flow.secrets.groups.destroy.url(),
                        { name: groupDrop.name },
                        {
                            preserveScroll: true,
                            // from the group's own page, go back to the list: the group is gone
                            onSuccess: () => groupName !== null && router.get(flow.secrets.index.url({ query: { tab: 'groups' } })),
                        },
                    )
                }
            >
                {groupDrop && groupDrop.usedBy.length > 0 ? (
                    <>
                        Flow refuses while a pipeline links it: {groupDrop.usedBy.join(', ')}. Take <code>groups: [{groupDrop.name}]</code>{' '}
                        out of {groupDrop.usedBy.length === 1 ? 'that pipeline' : 'those pipelines'} first.
                    </>
                ) : (
                    <>
                        This deletes the group and all {groupDrop ? groupDrop.secrets + groupDrop.variables : 0} value(s) in it. It can’t be
                        undone.
                    </>
                )}
            </ConfirmDialog>
        </FlowShell>
    );
}
