import { useEffect, useState } from "react";
import {
  currentAppVersion,
  hasDockVisibilitySetting,
  hasNativeAppLifecycle,
  readAutostart,
  readDesktopSettings,
  writeAutostart,
  writeDockIconVisibility,
  writeSilentStart,
  writeUpdateMirror,
  writeUpdatesPaused,
  type UpdateMirror,
} from "../../shared/native/appLifecycle";
import { updateStore, useUpdateStore } from "../../shared/store/updateStore";
import { Button } from "../../shared/ui/Button";
import { Select } from "../../shared/ui/Select";
import { Switch } from "../../shared/ui/Switch";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { formatBytes } from "../../shared/utils/numberFormat";
import styles from "./AppLifecycleSettingsCard.module.scss";

const MIRROR_OPTIONS = [
  { value: "github", label: t("GitHub 直连") },
  { value: "ghproxy", label: t("ghproxy.net 镜像") },
  { value: "gh-proxy.com", label: t("gh-proxy.com 镜像") },
];

export function AppLifecycleSettingsCard() {
  const message = useMessage();
  const native = hasNativeAppLifecycle();
  const dockVisibilitySetting = hasDockVisibilitySetting();
  const { availableVersion, checking, installing, progress, updatesPaused, updateMirror } = useUpdateStore();
  const updatePercent = progress && progress.total
    ? Math.min(100, Math.round((progress.downloaded / progress.total) * 100))
    : null;
  const [version, setVersion] = useState("…");
  const [autostart, setAutostart] = useState(false);
  const [loadingAutostart, setLoadingAutostart] = useState(native);
  const [silentStart, setSilentStart] = useState(false);
  const [dockIconVisible, setDockIconVisible] = useState(true);
  const [loadingDesktopSettings, setLoadingDesktopSettings] = useState(native);

  useEffect(() => {
    let disposed = false;
    void currentAppVersion().then((next) => { if (!disposed) setVersion(next); });
    void updateStore.refreshSettings();
    if (native) {
      void readAutostart()
        .then((enabled) => { if (!disposed) setAutostart(enabled); })
        .catch((cause) => message(cause instanceof Error ? cause.message : String(cause)))
        .finally(() => { if (!disposed) setLoadingAutostart(false); });
      void readDesktopSettings()
        .then((settings) => {
          if (disposed) return;
          setSilentStart(settings.silent_start);
          setDockIconVisible(settings.show_dock_icon);
        })
        .catch(() => {})
        .finally(() => {
          if (disposed) return;
          setLoadingDesktopSettings(false);
        });
    }
    return () => { disposed = true; };
  }, [message, native]);

  const toggleAutostart = async (enabled: boolean) => {
    try {
      setLoadingAutostart(true);
      await writeAutostart(enabled);
      setAutostart(await readAutostart());
      message(enabled ? t("已开启开机启动") : t("已关闭开机启动"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoadingAutostart(false);
    }
  };

  const toggleSilentStart = async (enabled: boolean) => {
    try {
      setLoadingDesktopSettings(true);
      await writeSilentStart(enabled);
      setSilentStart(enabled);
      message(enabled ? t("已开启静默启动") : t("已关闭静默启动"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoadingDesktopSettings(false);
    }
  };

  const toggleDockIcon = async (visible: boolean) => {
    try {
      setLoadingDesktopSettings(true);
      await writeDockIconVisibility(visible);
      setDockIconVisible(visible);
      message(visible ? t("已显示 Dock 栏图标") : t("已隐藏 Dock 栏图标"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setLoadingDesktopSettings(false);
    }
  };

  const toggleUpdatesPaused = async (paused: boolean) => {
    try {
      await writeUpdatesPaused(paused);
      await updateStore.setPaused(paused);
      message(paused ? t("已暂停更新") : t("已恢复更新"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    }
  };

  const changeUpdateMirror = async (mirror: string) => {
    try {
      await writeUpdateMirror(mirror as UpdateMirror);
      updateStore.setMirror(mirror);
      message(t("更新镜像已更新"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    }
  };

  const checkUpdate = async () => {
    try {
      const nextVersion = await updateStore.check();
      message(nextVersion ? t("发现新版本 {version}", { version: nextVersion }) : t("当前已是最新版本"));
    } catch (cause) {
      const error = cause instanceof Error ? cause.message : String(cause);
      message(t("检查更新失败：{error}", { error }));
    }
  };

  const updateNow = async () => {
    try {
      await updateStore.install();
    } catch (cause) {
      const error = cause instanceof Error ? cause.message : String(cause);
      message(t("安装更新失败：{error}", { error }));
    }
  };

  return <TitledCard title={t("应用设置")}>
    <div className={styles.row}>
      <div>
        <strong>{t("开机启动")}</strong>
        <small>{t("登录系统后自动启动 agent-control。")}</small>
      </div>
      <Switch
        checked={autostart}
        disabled={!native || loadingAutostart}
        label={t("开机启动")}
        onChange={(enabled) => void toggleAutostart(enabled)}
      />
    </div>
    {autostart && <div className={styles.row}>
      <div>
        <strong>{t("静默启动")}</strong>
        <small>{t("开机启动时不显示主窗口，仅保留系统托盘图标。")}</small>
      </div>
      <Switch
        checked={silentStart}
        disabled={!native || loadingDesktopSettings}
        label={t("静默启动")}
        onChange={(enabled) => void toggleSilentStart(enabled)}
      />
    </div>}
    {dockVisibilitySetting && <div className={styles.row}>
      <div>
        <strong>{t("在 Dock 栏显示")}</strong>
        <small>{t("关闭后隐藏 Dock 栏图标，仍可通过菜单栏图标打开应用。")}</small>
      </div>
      <Switch
        checked={dockIconVisible}
        disabled={loadingDesktopSettings}
        label={t("在 Dock 栏显示")}
        onChange={(visible) => void toggleDockIcon(visible)}
      />
    </div>}
    <div className={styles.row}>
      <div>
        <strong>{t("更新镜像")}</strong>
        <small>{t("选择下载更新包时使用的镜像源。")}</small>
      </div>
      <Select
        value={updateMirror}
        options={MIRROR_OPTIONS}
        disabled={!native}
        ariaLabel={t("更新镜像")}
        onChange={(value) => void changeUpdateMirror(value)}
      />
    </div>
    <div className={styles.row}>
      <div>
        <strong>{t("暂停更新")}</strong>
        <small>{updatesPaused
          ? t("更新已暂停：不会自动检查更新，也无法手动检查。")
          : t("暂停后应用不会自动检查更新。")}</small>
      </div>
      <Switch
        checked={updatesPaused}
        disabled={!native}
        label={t("暂停更新")}
        onChange={(paused) => void toggleUpdatesPaused(paused)}
      />
    </div>
    <div className={styles.row}>
      <div>
        <strong>{t("软件更新")}</strong>
        <small>{updatesPaused
          ? t("更新已暂停")
          : availableVersion
            ? t("版本 {version} 可以安装", { version: availableVersion })
            : t("当前版本 {version}", { version })}</small>
      </div>
      {availableVersion
        ? <Button size="small" variant="primary" disabled={installing || updatesPaused} onClick={() => void updateNow()}>
            {installing ? t("安装中…") : t("下载并安装")}
            <span className={styles.updateDot} aria-hidden="true" />
          </Button>
        : <Button size="small" disabled={!native || checking || updatesPaused} onClick={() => void checkUpdate()}>
            {checking ? t("检查中…") : updatesPaused ? t("更新已暂停") : t("检查更新")}
          </Button>}
    </div>
    {installing && <div className={styles.updateProgressRow}>
      <div
        className={styles.updateProgress}
        role="progressbar"
        aria-label={t("更新下载进度")}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={updatePercent ?? undefined}
      >
        <span
          className={styles.updateProgressFill}
          style={{ width: `${updatePercent ?? 100}%` }}
        />
      </div>
      <span className={styles.updateProgressLabel}>
        {updatePercent != null
          ? `${updatePercent}%`
          : progress && progress.downloaded > 0
            ? formatBytes(progress.downloaded)
            : t("安装中…")}
      </span>
    </div>}
  </TitledCard>;
}
