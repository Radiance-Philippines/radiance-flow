import * as React from "react"
import {
  ChevronLeftIcon,
  ChevronRightIcon,
  MoreHorizontalIcon,
} from "lucide-react"

import { cn } from "@/lib/utils"
import { buttonVariants, type Button } from "@/components/ui/button"

function Pagination({ className, ...props }: React.ComponentProps<"nav">) {
  return (
    <nav
      role="navigation"
      aria-label="pagination"
      data-slot="pagination"
      className={cn("mx-auto flex w-full justify-center", className)}
      {...props}
    />
  )
}

function PaginationContent({
  className,
  ...props
}: React.ComponentProps<"ul">) {
  return (
    <ul
      data-slot="pagination-content"
      className={cn("flex flex-row items-center gap-1", className)}
      {...props}
    />
  )
}

function PaginationItem({ ...props }: React.ComponentProps<"li">) {
  return <li data-slot="pagination-item" {...props} />
}

// The Previous/Next words show when the list (its @container/datatable) has the room, not the window.
// EXTENDED (V-UI-17: extend, don't fork): the official PaginationLink is an <a> for server-side page
// links. Our resource lists paginate client-side (TanStack), so a link with an href is wrong — it must
// be a real, keyboard-focusable <button> (accessibility is non-negotiable). This stays a SUPERSET of
// the shadcn API: pass `href` and it renders an <a> exactly as upstream; omit it (pass `onClick`) and it
// renders a <button>. Adds a `disabled` convenience for the first/prev/next/last edges.
type PaginationLinkProps = {
  isActive?: boolean
  disabled?: boolean
  href?: string
} & Pick<React.ComponentProps<typeof Button>, "size"> &
  React.HTMLAttributes<HTMLElement>

function PaginationLink({
  className,
  isActive,
  disabled,
  href,
  size = "icon",
  ...props
}: PaginationLinkProps) {
  const classes = cn(
    buttonVariants({ variant: isActive ? "outline" : "ghost", size }),
    disabled && "pointer-events-none opacity-50",
    className
  )
  const shared = {
    "aria-current": isActive ? ("page" as const) : undefined,
    "data-slot": "pagination-link",
    "data-active": isActive,
    className: classes,
  }
  return href !== undefined ? (
    <a href={href} aria-disabled={disabled || undefined} {...shared} {...props} />
  ) : (
    <button type="button" disabled={disabled} {...shared} {...props} />
  )
}

function PaginationPrevious({
  className,
  ...props
}: React.ComponentProps<typeof PaginationLink>) {
  return (
    <PaginationLink
      aria-label="Go to previous page"
      size="default"
      className={cn("gap-1 px-2.5 sm:pl-2.5", className)}
      {...props}
    >
      <ChevronLeftIcon />
      <span className="hidden @md/datatable:block">Previous</span>
    </PaginationLink>
  )
}

function PaginationNext({
  className,
  ...props
}: React.ComponentProps<typeof PaginationLink>) {
  return (
    <PaginationLink
      aria-label="Go to next page"
      size="default"
      className={cn("gap-1 px-2.5 sm:pr-2.5", className)}
      {...props}
    >
      <span className="hidden @md/datatable:block">Next</span>
      <ChevronRightIcon />
    </PaginationLink>
  )
}

function PaginationEllipsis({
  className,
  ...props
}: React.ComponentProps<"span">) {
  return (
    <span
      aria-hidden
      data-slot="pagination-ellipsis"
      className={cn("flex size-9 items-center justify-center", className)}
      {...props}
    >
      <MoreHorizontalIcon className="size-4" />
      <span className="sr-only">More pages</span>
    </span>
  )
}

export {
  Pagination,
  PaginationContent,
  PaginationLink,
  PaginationItem,
  PaginationPrevious,
  PaginationNext,
  PaginationEllipsis,
}
