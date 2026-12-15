/** Small shared UI primitives: toasts, context menu, empty state, skeletons, dialog shell. */
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type SelectHTMLAttributes,
} from "react";
import { useToasts, type Toast } from "../state/ToastContext";
import { useT } from "../lib/i18n";
import { usePaneVisible } from "./Pane";
import { classNames } from "../lib/util";
import { IconCheck, IconAlert, IconInfo, IconX, IconChevronDown } from "./icons";
import "../styles/supportDialogs.css";

// ------------------------------------------------------------------- select

/**
 * Themed dropdown.
 *
 * Deliberately still a native `<select>`: the browser keeps the whole keyboard
 * and screen-reader contract (type-ahead, arrow keys, Escape, platform popup)
 * that a hand-rolled listbox would have to re-earn. We only remove the native
 * bezel via `appearance: none` (see `select.field` in index.css) and draw the
 * chevron ourselves so it matches the icon set.
 */
export function Select({
  className,
  wrapperClassName,
  children,
  ...rest
}: SelectHTMLAttributes<HTMLSelectElement> & { wrapperClassName?: string }): ReactNode {
  return (
    <span className={classNames("relative block", wrapperClassName)}>
      <select className={classNames("field", className)} {...rest}>
        {children}
      </select>
      <IconChevronDown
        size={14}
        className="pointer-events-none absolute end-2 top-1/2 -translate-y-1/2 text-tertiary"
      />
    </span>
  );
}

// ------------------------------------------------------------------- toasts

export function ToastShelf(): ReactNode {
  const { toasts, dismiss } = useToasts();
  return (
    <div
      className="pointer-events-none fixed inset-x-4 bottom-4 z-50 flex flex-col gap-2"
      role="status"
      aria-live="polite"
    >
      {toasts.map((t) => (
        <ToastCard key={t.id} toast={t} onDismiss={() => dismiss(t.id)} />
      ))}
    </div>
  );
}

function ToastCard({ toast, onDismiss }: { toast: Toast; onDismiss: () => void }): ReactNode {
  const t = useT();
  const color =
    toast.kind === "success"
      ? "text-success"
      : toast.kind === "warning"
        ? "text-warning"
        : toast.kind === "danger"
          ? "text-danger"
          : "text-secondary";
  return (
    <div
      // An error is the one kind a person must not miss, so it interrupts
      // instead of queueing behind whatever was being read. Everything else
      // stays polite: "copied" is not worth talking over the screen reader.
      role={toast.kind === "danger" ? "alert" : undefined}
      aria-live={toast.kind === "danger" ? "assertive" : undefined}
      className={`toast-in pointer-events-auto flex w-full max-w-sm items-center gap-2.5 rounded-md border border-subtle bg-raised px-3.5 py-2.5 shadow-(--shadow-pop) ${toast.placement === "side" ? "self-end" : "self-center"}`}
    >
      <span className={color}>
        {toast.kind === "success" ? (
          <IconCheck size={16} />
        ) : toast.kind === "info" ? (
          // Not the same glyph as success: an info toast that ticks looks like
          // something was done, and the tick is the one icon in the set that
          // carries that meaning.
          <IconInfo size={16} />
        ) : (
          <IconAlert size={16} />
        )}
      </span>
      <span className="min-w-0 flex-1 text-sm text-primary">{toast.message}</span>
      {toast.actionLabel ? (
        <button
          type="button"
          className="shrink-0 text-sm font-medium text-accent hover:underline"
          onClick={() => {
            toast.onAction?.();
            onDismiss();
          }}
        >
          {toast.actionLabel}
        </button>
      ) : null}
      <button
        type="button"
        aria-label={t("common.dismiss")}
        className="shrink-0 text-tertiary hover:text-primary"
        onClick={onDismiss}
      >
        <IconX size={14} />
      </button>
    </div>
  );
}

// ------------------------------------------------------------- context menu

export interface MenuItem {
  label: string;
  danger?: boolean;
  disabled?: boolean;
  /**
   * Why this item is disabled, in words.
   *
   * A greyed-out row with no reason is a dead end: the person cannot tell
   * whether the app has forgotten something, whether they have to do
   * something first, or whether the row is simply broken. The reason is
   * shown as a tooltip and read out by a screen reader.
   */
  disabledReason?: string;
  separatorAbove?: boolean;
  onSelect: () => void;
}

export function ContextMenu({
  x,
  y,
  items,
  onClose,
}: {
  x: number;
  y: number;
  items: MenuItem[];
  onClose: () => void;
}): ReactNode {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ x, y });

  useLayoutEffect(() => {
    const opener = document.activeElement;
    ref.current?.querySelector<HTMLButtonElement>("button:enabled")?.focus({ preventScroll: true });
    return () => {
      if (opener instanceof HTMLElement && opener.isConnected && ref.current?.contains(document.activeElement)) {
        opener.focus({ preventScroll: true });
      }
    };
  }, []);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    setPos({
      x: Math.max(8, Math.min(x, window.innerWidth - r.width - 8)),
      y: Math.max(8, Math.min(y, window.innerHeight - r.height - 8)),
    });
  }, [x, y]);

  useEffect(() => {
    const close = (): void => onClose();
    const key = (e: KeyboardEvent): void => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("keydown", key);
    window.addEventListener("blur", close);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("keydown", key);
      window.removeEventListener("blur", close);
    };
  }, [onClose]);

  return (
    <div
      ref={ref}
      role="menu"
      className="support-context-menu fade-in fixed z-50 max-h-[calc(100vh-16px)] min-w-44 overflow-y-auto rounded-md border border-subtle bg-raised p-1 shadow-(--shadow-pop)"
      style={{ left: pos.x, top: pos.y }}
      onPointerDown={(e) => e.stopPropagation()}
      onKeyDown={e => {
        if (e.key === "Tab") {
          onClose();
          return;
        }
        if (!["Home", "End", "ArrowUp", "ArrowDown"].includes(e.key)) return;
        e.preventDefault();
        e.stopPropagation();
        const rows = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>("button:enabled"));
        const current = rows.indexOf(document.activeElement as HTMLButtonElement);
        const next = e.key === "Home" ? 0 : e.key === "End" ? rows.length - 1 :
          (current + (e.key === "ArrowUp" ? -1 : 1) + rows.length) % rows.length;
        rows[next]?.focus();
      }}
    >
      {items.map((item, i) => (
        <div key={`${item.label}-${i}`}>
          {item.separatorAbove ? <div className="mx-2 my-1 border-t border-subtle" /> : null}
          <button
            type="button"
            role="menuitem"
            disabled={item.disabled}
            // The reason is in the tooltip for a mouse, and in the text for
            // a screen reader: a disabled row is skipped by the tab order, so
            // the tooltip alone would never be read by the people who most
            // need to be told.
            title={item.disabled ? item.disabledReason : undefined}
            className={classNames(
              "block w-full rounded-sm px-2.5 py-1.5 text-start text-sm",
              item.disabled
                ? "cursor-default text-tertiary"
                : item.danger
                  ? "text-danger hover:bg-danger-subtle"
                  : "text-primary hover:bg-inset",
            )}
            onClick={() => {
              if (item.disabled) return;
              onClose();
              item.onSelect();
            }}
          >
            {item.label}
            {item.disabled && item.disabledReason ? (
              <span className="sr-only"> — {item.disabledReason}</span>
            ) : null}
          </button>
        </div>
      ))}
    </div>
  );
}

// --------------------------------------------------------------- empty state

export function EmptyState({
  icon,
  title,
  body,
  primary,
  secondary,
  extra,
}: {
  icon?: ReactNode;
  title: string;
  body?: string;
  primary?: { label: string; onClick: () => void; disabled?: boolean };
  secondary?: { label: string; onClick: () => void };
  /** Role buttons or other composed actions, shown after the plain ones. */
  extra?: ReactNode;
}): ReactNode {
  return (
    <div className="flex h-full min-h-64 flex-col items-center justify-center gap-3 px-8 text-center">
      {icon ? <div className="text-tertiary">{icon}</div> : null}
      <h2 className="text-lg font-semibold text-primary">{title}</h2>
      {body ? <p className="max-w-md text-sm text-secondary">{body}</p> : null}
      {extra ? <div className="mt-2">{extra}</div> : null}
      <div className="mt-2 flex items-center gap-3">
        {primary ? (
          <button type="button" className="btn-primary" onClick={primary.onClick} disabled={primary.disabled}>
            {primary.label}
          </button>
        ) : null}
        {secondary ? (
          <button type="button" className="btn-secondary" onClick={secondary.onClick}>
            {secondary.label}
          </button>
        ) : null}
      </div>
    </div>
  );
}

// ----------------------------------------------------------------- skeleton

export function TileSkeleton(): ReactNode {
  return (
    <div className="overflow-hidden rounded-md border border-subtle bg-surface">
      <div className="skeleton aspect-[16/10]" />
      <div className="space-y-2 p-3">
        <div className="skeleton h-3.5 w-2/3 rounded" />
        <div className="skeleton h-3 w-1/2 rounded" />
      </div>
    </div>
  );
}

// -------------------------------------------------------------- dialog shell

export function Dialog({
  title,
  onClose,
  children,
  width = 520,
  danger = false,
  initialFocusSelector,
  headerContent,
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
  width?: number;
  danger?: boolean;
  initialFocusSelector?: string;
  headerContent?: ReactNode;
}): ReactNode {
  const ref = useRef<HTMLDivElement>(null);
  const t = useT();
  // A dialog outside the focused pane must neither take the focus nor answer
  // the keyboard. Both effects below listen outside this subtree, so neither
  // hiding the pane nor merely not being the pane in use reaches them.
  //
  // In a split that dialog may be perfectly visible while it waits: a
  // credential prompt can appear in the pane next door while the user is
  // typing in this one. It stays inert deliberately, because an Escape means
  // the pane the user is working in, and stealing the focus would pull them
  // out of it. Clicking that pane hands it both.
  const owns = usePaneVisible();

  /**
   * The focus comes back to where it was.
   *
   * A native `<dialog>` returned the focus to the element that opened it
   * when it closed, and this shared component did not, so closing a dialog
   * dropped the focus onto the page and a keyboard user had to tab from the
   * top again to get back to where they were.
   *
   * The element is remembered on open and focused on close, and it is
   * remembered only if it is still in the document: a button that opened a
   * dialog and has since been removed cannot be focused, and asking for it
   * would throw the focus nowhere at all.
   */
  const opener = useRef<HTMLElement | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el || !owns) return;
    if (opener.current === null) {
      opener.current = document.activeElement as HTMLElement | null;
    }
    const target = initialFocusSelector
      ? el.querySelector<HTMLElement>(initialFocusSelector)
      : el.querySelector<HTMLElement>("[data-autofocus]") ??
        el.querySelector<HTMLElement>("form input, form select, form textarea") ??
        el.querySelector<HTMLElement>("input, select, button");
    (target ?? el).focus();
    return () => {
      const back = opener.current;
      opener.current = null;
      if (back && back.isConnected) back.focus();
    };
  }, [initialFocusSelector, owns]);

  useEffect(() => {
    if (!owns) return;
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose();
      }
      if (e.key === "Tab" && ref.current) {
        // A simple focus trap.
        //
        // DISABLED elements are left out on purpose. A disabled button is
        // skipped by the tab order, so including one at the end of the list
        // makes the wrap-around land on something the user cannot reach, and
        // the trap never fires: Tab walks out of the dialog instead.
        const focusables = Array.from(
          ref.current.querySelectorAll<HTMLElement>(
            "button, input, select, textarea, a[href], summary, [contenteditable=true], [tabindex]",
          ),
        ).filter((element) => {
          const inTabOrder = element.tabIndex >= 0 ||
            (!element.hasAttribute("tabindex") && element.matches("summary, [contenteditable=true]"));
          return inTabOrder && !element.matches(":disabled")
            && !element.closest("[inert]") && element.getClientRects().length > 0
            && getComputedStyle(element).visibility === "visible";
        });
        if (focusables.length === 0) {
          e.preventDefault();
          ref.current.focus();
          return;
        }
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        const focusOutside = !ref.current.contains(document.activeElement) || document.activeElement === ref.current;
        if (e.shiftKey && (focusOutside || document.activeElement === first)) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && (focusOutside || document.activeElement === last)) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose, owns]);

  const style: CSSProperties = { width, maxWidth: "calc(100vw - 32px)" };

  return (
    <div
      className="fade-in fixed inset-0 z-40 flex items-center justify-center bg-scrim"
      onPointerDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        ref={ref}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-label={title}
        className={classNames(
          "support-dialog max-h-[85vh] overflow-y-auto rounded-lg border bg-surface shadow-(--shadow-pop)",
          headerContent ? "scroll-pt-24 min-[480px]:scroll-pt-16" : "scroll-pt-14",
          danger ? "border-danger" : "border-subtle",
        )}
        style={style}
      >
        <div className={classNames(
          "support-dialog-header sticky top-0 z-10 items-center border-b border-subtle bg-surface px-5 py-3.5",
          headerContent ? "grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-2 min-[480px]:grid-cols-[auto_minmax(0,1fr)_auto]" : "flex justify-between",
        )}>
          <h2 className={classNames("min-w-0 text-base font-semibold", danger ? "text-danger" : "text-primary")}>
            {title}
          </h2>
          <button
            type="button"
            aria-label={t("common.closeDialog")}
            className={classNames(
              "rounded-sm p-1 text-tertiary hover:text-primary",
              headerContent ? "col-start-2 row-start-1 grid size-8 place-items-center hover:bg-inset min-[480px]:col-start-3" : undefined,
            )}
            onClick={onClose}
          >
            <IconX size={16} />
          </button>
          {headerContent && (
            <div className="col-span-2 row-start-2 min-w-0 min-[480px]:col-span-1 min-[480px]:col-start-2 min-[480px]:row-start-1">
              {headerContent}
            </div>
          )}
        </div>
        <div className="support-dialog-body p-5">{children}</div>
      </div>
    </div>
  );
}
