import type { ReactNode } from "react";

export default function Modal({
  title,
  icon,
  onClose,
  children,
  wide,
}: {
  title: string;
  icon?: string;
  onClose: () => void;
  children: ReactNode;
  wide?: boolean;
}) {
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm p-gutter-xl"
      onClick={onClose}
    >
      <div
        className={`bg-matte-slate border border-panel-border rounded-lg node-shadow flex flex-col max-h-[86vh] ${
          wide ? "w-[940px]" : "w-[660px]"
        } max-w-full`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="h-14 shrink-0 px-gutter-lg border-b border-panel-border flex items-center justify-between gap-gutter-md">
          <div className="flex items-center gap-gutter-sm min-w-0">
            {icon && <span className="material-symbols-outlined text-body-md text-architect-cyan">{icon}</span>}
            <h2 className="font-headline text-headline-md text-on-surface truncate">{title}</h2>
          </div>
          <button
            onClick={onClose}
            className="material-symbols-outlined text-body-md text-on-surface-variant hover:text-on-surface shrink-0"
            aria-label="Close"
          >
            close
          </button>
        </header>
        <div className="flex-1 overflow-y-auto p-gutter-lg">{children}</div>
      </div>
    </div>
  );
}
