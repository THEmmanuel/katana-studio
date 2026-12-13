import { useEffect, useState } from "react";
import Modal from "./Modal";
import { getMonitorSettings, saveMonitorSettings, killServer } from "../bridge";
import type { MonitorSettings } from "../types";

const inputCls =
  "w-full px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-sm text-on-surface placeholder:text-on-surface-muted focus:outline-none focus:border-outline-strong";

export default function MonitorSettingsModal({ onClose }: { onClose: () => void }) {
  const [settings, setSettings] = useState<MonitorSettings | null>(null);
  const [port, setPort] = useState("8787");
  const [localModel, setLocalModel] = useState("");
  const [cloudModel, setCloudModel] = useState("");
  const [launchStrata, setLaunchStrata] = useState(false);
  const [status, setStatus] = useState<{ msg: string; ok: boolean } | null>(null);
  const [killing, setKilling] = useState(false);

  const apply = (s: MonitorSettings) => {
    setSettings(s);
    setPort(String(s.port));
    setLocalModel(s.local_model);
    setCloudModel(s.cloud_model);
    setLaunchStrata(s.launch_strata);
  };

  useEffect(() => {
    getMonitorSettings().then(apply);
  }, []);

  const flash = (msg: string, ok: boolean) => {
    setStatus({ msg, ok });
    window.setTimeout(() => setStatus(null), 4000);
  };

  const save = async () => {
    const parsed = Number.parseInt(port, 10);
    if (!Number.isFinite(parsed) || parsed < 1 || parsed > 65535) {
      flash("Port must be between 1 and 65535.", false);
      return;
    }
    const res = await saveMonitorSettings({
      port: parsed,
      local_model: localModel.trim(),
      cloud_model: cloudModel.trim(),
      launch_strata: launchStrata,
    });
    if (!res.ok) {
      flash("Could not save — is the Katana gateway running?", false);
      return;
    }
    apply(res.settings);
    flash("Monitor settings saved to katana.db.", true);
  };

  const command = `katana start local monitor --port ${port || "8787"}${
    localModel.trim() ? ` --local-model ${localModel.trim()}` : ""
  }${cloudModel.trim() ? ` --cloud-model ${cloudModel.trim()}` : ""}${
    launchStrata ? " --launch-strata" : ""
  }`;

  const copyCommand = async () => {
    try {
      await navigator.clipboard.writeText(command);
      flash("Launch command copied.", true);
    } catch {
      flash("Clipboard unavailable.", false);
    }
  };

  const kill = async () => {
    if (
      !window.confirm(
        "Kill the Katana gateway server? Everything served on this port stops until you restart it (katana start)."
      )
    )
      return;
    setKilling(true);
    const res = await killServer();
    setKilling(false);
    flash(res.ok ? `Server killed — ${res.message}` : `Kill failed — ${res.message}`, res.ok);
  };

  return (
    <Modal title="Monitor Settings" icon="monitor_heart" onClose={onClose}>
      <div className="flex flex-col gap-gutter-lg">
        <p className="font-body text-body-sm text-on-surface-variant">
          Defaults for the headless <span className="font-mono text-mono-xs text-architect-cyan">katana start local monitor</span>{" "}
          dashboard. Saved to <span className="font-mono text-mono-xs">katana.db</span>; CLI flags still override them.
        </p>

        <div className="grid grid-cols-2 gap-gutter-md">
          <label className="flex flex-col gap-gutter-xs">
            <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Port</span>
            <input
              className={inputCls}
              value={port}
              onChange={(e) => setPort(e.target.value)}
              inputMode="numeric"
              placeholder="8787"
            />
          </label>
          <label className="flex flex-col gap-gutter-xs">
            <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Endpoint</span>
            <div className="px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-sm text-architect-cyan truncate">
              {settings ? settings.endpoint : `http://127.0.0.1:${port || "8787"}/v1`}
            </div>
          </label>
        </div>

        <label className="flex flex-col gap-gutter-xs">
          <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
            Local Strata / Qwen model
          </span>
          <input
            className={inputCls}
            value={localModel}
            onChange={(e) => setLocalModel(e.target.value)}
            placeholder="qwen4-35b-a3b-ud-iq4_xs"
          />
          <span className="font-mono text-mono-xs text-on-surface-muted">
            Leave blank to auto-detect the active Strata model at launch.
          </span>
        </label>

        <label className="flex flex-col gap-gutter-xs">
          <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
            Cloud model (OpenRouter)
          </span>
          <input
            className={inputCls}
            value={cloudModel}
            onChange={(e) => setCloudModel(e.target.value)}
            placeholder="google/gemini-2.5-flash"
          />
          <span className="font-mono text-mono-xs text-on-surface-muted">
            Try <span className="text-on-surface-variant">google/gemini-neon</span> or any OpenRouter slug.
            API keys are managed in Provider &amp; MCP Vault.
          </span>
        </label>

        <label className="flex items-center gap-gutter-sm px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border">
          <input
            type="checkbox"
            checked={launchStrata}
            onChange={(e) => setLaunchStrata(e.target.checked)}
            className="accent-architect-cyan"
          />
          <span className="font-body text-body-sm text-on-surface">
            Auto-launch <span className="font-mono text-mono-xs">strata serve</span> when Strata is offline and on PATH
          </span>
        </label>

        <section className="flex flex-col gap-gutter-xs">
          <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
            Launch command
          </span>
          <div className="flex items-center gap-gutter-sm">
            <code className="flex-1 min-w-0 px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface-elevated truncate">
              {command}
            </code>
            <button
              type="button"
              onClick={copyCommand}
              className="inline-flex items-center gap-1 px-gutter-sm py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border hover:border-outline-strong font-label text-label-sm text-on-surface-variant hover:text-on-surface transition-colors"
            >
              <span className="material-symbols-outlined text-body-sm">content_copy</span>
              Copy
            </button>
          </div>
        </section>

        <section className="flex flex-col gap-gutter-xs">
          <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
            Server control
          </span>
          <div className="flex items-center gap-gutter-sm">
            <button
              type="button"
              onClick={kill}
              disabled={killing}
              className="inline-flex items-center gap-1 px-gutter-md py-gutter-xs rounded-sm bg-amber-container border border-reviewer-amber font-label text-label-md text-on-amber-container hover:opacity-90 disabled:opacity-50"
            >
              <span className="material-symbols-outlined text-body-sm">power_settings_new</span>
              {killing ? "Killing…" : "Kill Server"}
            </button>
            <span className="font-body text-body-sm text-on-surface-muted">
              Stops the gateway now — same switch as pressing{" "}
              <span className="font-mono text-mono-xs text-on-surface">x</span> in the terminal
              monitor. Restart with{" "}
              <span className="font-mono text-mono-xs text-on-surface">katana start</span>.
            </span>
          </div>
        </section>

        {status && (
          <div
            className={`px-gutter-sm py-gutter-xs rounded-sm border font-mono text-mono-xs ${
              status.ok
                ? "bg-emerald-container border-swarm-emerald text-on-emerald-container"
                : "bg-amber-container border-reviewer-amber text-on-amber-container"
            }`}
          >
            {status.msg}
          </div>
        )}

        <div className="flex items-center justify-end gap-gutter-sm pt-gutter-sm border-t border-panel-border">
          <button
            type="button"
            onClick={onClose}
            className="px-gutter-md py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border font-label text-label-md text-on-surface-variant hover:text-on-surface"
          >
            Close
          </button>
          <button
            type="button"
            onClick={save}
            className="px-gutter-md py-gutter-xs rounded-sm bg-architect-cyan text-on-architect-cyan font-label text-label-md hover:opacity-90"
          >
            Save settings
          </button>
        </div>
      </div>
    </Modal>
  );
}
