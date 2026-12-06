import { useEffect, useState } from "react";
import { api, type VersionKeeperStatus } from "../../shared/api";
import { Switch } from "../../shared/ui/Switch";
import { useMessage } from "../../shared/ui/message";
import styles from "./PluginVersionKeeperPanel.module.scss";

export function PluginVersionKeeperPanel() {
  const message = useMessage();
  const [status, setStatus] = useState<VersionKeeperStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const report = (cause: unknown) => message(cause instanceof Error ? cause.message : String(cause), { duration: 5000 });

  useEffect(() => {
    void api.versionKeeperStatus().then(setStatus).catch(report);
  }, []);

  const setHeld = async (held: boolean) => {
    try {
      setBusy(true);
      setStatus(await api.setVersionKeeper(held));
      message(held ? t("已保持当前版本") : t("已恢复自动更新"));
    } catch (cause) {
      report(cause);
    } finally {
      setBusy(false);
    }
  };

  return <div className={styles.content}>
    <div className={styles.row}>
      <span>{t("当前 agent-control 版本")}</span>
      <strong>{status?.version ?? t("未找到")}</strong>
    </div>
    <p className={styles.explanation}>
      {t("Cursor 的 Agent 循环在云端执行，本地安装的只是界面。保持当前版本不会影响 Agent 能力，还能避免客户端更新后本地后端失效。")}
    </p>
    <div className={styles.row}>
      <div className={styles.description}>
        <strong>{t("保持当前版本")}</strong>
        <small>{status?.held ? t("当前版本已保持，客户端不会自动更新。") : t("开启后关闭客户端自动更新并锁定安装包。")}</small>
      </div>
      <Switch
        label={t("保持当前版本")}
        checked={status?.held ?? false}
        disabled={!status?.supported || busy}
        onChange={(held) => void setHeld(held)}
      />
    </div>
    {status?.platform === "linux" && <small className={styles.hint}>
      {t("Linux 会弹出系统密码框并执行 apt-mark hold cursor；关闭保持时执行 apt-mark unhold cursor。")}
    </small>}
    {status?.settings_path && <small className={styles.hint}>{t("Cursor 用户设置：{path}", { path: status.settings_path })}</small>}
    {status && !status.supported && <small className={styles.hint}>{t("未找到 Cursor 安装，无法保持版本。")}</small>}
  </div>;
}
