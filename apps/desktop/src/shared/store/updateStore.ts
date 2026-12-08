import { listen } from "@tauri-apps/api/event";
import { useSyncExternalStore } from "react";
import {
  checkForUpdate,
  hasNativeAppLifecycle,
  installUpdate,
  readDesktopSettings,
  type AppUpdate,
} from "../native/appLifecycle";

export type UpdateProgress = {
  downloaded: number;
  total: number | null;
  phase: "downloading" | "installing";
};

export type UpdateSnapshot = {
  availableVersion: string | null;
  checking: boolean;
  installing: boolean;
  progress: UpdateProgress | null;
  updatesPaused: boolean;
  updateMirror: string;
};

let snapshot: UpdateSnapshot = {
  availableVersion: null,
  checking: false,
  installing: false,
  progress: null,
  updatesPaused: false,
  updateMirror: "github",
};
let availableUpdate: AppUpdate | null = null;
let pendingCheck: Promise<string | null> | null = null;
let settingsLoaded: Promise<void> | null = null;
const listeners = new Set<() => void>();

function update(patch: Partial<UpdateSnapshot>) {
  snapshot = { ...snapshot, ...patch };
  listeners.forEach((listener) => listener());
}

async function replaceAvailableUpdate(next: AppUpdate | null) {
  const previous = availableUpdate;
  availableUpdate = next;
  update({ availableVersion: next?.version ?? null });
  if (previous && previous !== next) await previous.close();
}

export const updateStore = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
  getSnapshot: () => snapshot,

  async refreshSettings(): Promise<void> {
    if (!hasNativeAppLifecycle()) return;
    try {
      const settings = await readDesktopSettings();
      update({ updatesPaused: settings.updates_paused, updateMirror: settings.update_mirror });
    } catch {
      // Settings stay at their previous values when the store is unavailable.
    }
  },

  /// 检查前先加载一次设置,保证暂停状态下前端不会发起自动检查。
  async ensureSettingsLoaded(): Promise<void> {
    if (!hasNativeAppLifecycle()) return;
    settingsLoaded ??= this.refreshSettings();
    await settingsLoaded;
  },

  async setPaused(paused: boolean): Promise<void> {
    update({ updatesPaused: paused });
    if (paused && availableUpdate) await replaceAvailableUpdate(null);
  },

  setMirror(mirror: string): void {
    update({ updateMirror: mirror });
  },

  async check(): Promise<string | null> {
    if (!hasNativeAppLifecycle()) return null;
    await this.ensureSettingsLoaded();
    if (snapshot.updatesPaused) {
      await replaceAvailableUpdate(null);
      return null;
    }
    if (pendingCheck) return pendingCheck;
    update({ checking: true });
    pendingCheck = (async () => {
      const next = await checkForUpdate();
      await replaceAvailableUpdate(next);
      return next?.version ?? null;
    })();
    try {
      return await pendingCheck;
    } finally {
      pendingCheck = null;
      update({ checking: false });
    }
  },

  async install(): Promise<void> {
    const current = availableUpdate;
    if (!current) return;
    update({ installing: true, progress: null });
    const unlisten = await listen<UpdateProgress>("update-progress", ({ payload }) => {
      update({ progress: payload });
    }).catch(() => null);
    try {
      await installUpdate(current);
    } finally {
      unlisten?.();
      update({ installing: false, progress: null });
    }
  },
};

export function useUpdateStore(): UpdateSnapshot {
  return useSyncExternalStore(updateStore.subscribe, updateStore.getSnapshot);
}
