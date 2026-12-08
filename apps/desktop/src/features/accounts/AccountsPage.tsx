import { useEffect, useState } from "react";
import { api, type CursorAccountsView, type LocalCursorAccountInput, type SavedCursorAccount } from "../../shared/api";
import { PageContent } from "../../shell/layout/PageContent";
import { Button } from "../../shared/ui/Button";
import { TextInput } from "../../shared/ui/FormControls";
import { Icon } from "../../shared/ui/Icon";
import { TitledCard } from "../../shared/ui/TitledCard";
import { userIcon, trashIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import { appStore, useAppStore } from "../../shared/store/appStore";
import styles from "./AccountsPage.module.scss";

export function AccountsPage() {
  const message = useMessage();
  const { cursorBusy } = useAppStore();
  const [view, setView] = useState<CursorAccountsView | null>(null);
  const [draft, setDraft] = useState<LocalCursorAccountInput>({ display_name: "", email: "", avatar_url: null });
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);

  const report = (cause: unknown) => message(cause instanceof Error ? cause.message : String(cause));
  const apply = (next: CursorAccountsView) => {
    setView(next);
    setDraft(next.local);
    setEditing(false);
  };

  useEffect(() => {
    const refresh = () => void api.cursorAccounts().then(apply).catch(report);
    refresh();
    const onVisible = () => {
      if (document.visibilityState === "visible") refresh();
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", onVisible);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", onVisible);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [message]);

  async function run(label: string, action: () => Promise<CursorAccountsView>) {
    setBusy(label);
    try {
      apply(await action());
    } catch (cause) {
      report(cause);
    } finally {
      setBusy(null);
    }
  }

  async function saveLocal() {
    setSaving(true);
    try {
      apply(await api.updateLocalCursorAccount(draft));
      message(t("本地账号已保存，重启 Cursor 后完全生效。"));
    } catch (cause) {
      report(cause);
    } finally {
      setSaving(false);
    }
  }

  const active = view?.active ?? "signed_out";
  const localActive = active === "local";

  const content = <div className={styles.page}>
    <TitledCard
      title={<div className={styles.title}><Icon icon={userIcon} size="1.1em" /><span>{t("本地免登录账号")}</span>{localActive && <span className={styles.badge}>{t("当前账号")}</span>}</div>}
      action={editing
        ? <div className={styles.actions}>
          <Button size="small" disabled={saving} onClick={() => { setEditing(false); if (view) setDraft(view.local); }}>{t("取消")}</Button>
          <Button variant="primary" size="small" disabled={saving} onClick={() => void saveLocal()}>{saving ? t("保存中…") : t("保存")}</Button>
        </div>
        : <div className={styles.actions}>
          {!localActive && <Button size="small" disabled={busy !== null} onClick={() => {
            void run("activate-local", async () => {
              const next = await api.activateLocalCursorAccount();
              message(t("已切换到本地账号，重启 Cursor 后生效。"));
              return next;
            });
          }}>{t("切换到此账号")}</Button>}
          <Button size="small" disabled={!view} onClick={() => setEditing(true)}>{t("编辑")}</Button>
        </div>}
    >
      <div className={styles.identity}>
        <Avatar url={editing ? draft.avatar_url : view?.local.avatar_url ?? null} name={editing ? draft.display_name : view?.local.display_name ?? ""} />
        {editing ? <div className={styles.fields}>
          <label className={styles.field}>
            <span>{t("显示名称")}</span>
            <TextInput
              value={draft.display_name}
              aria-label={t("显示名称")}
              onChange={(event) => setDraft({ ...draft, display_name: event.target.value })}
            />
          </label>
          <label className={styles.field}>
            <span>{t("邮箱")}</span>
            <TextInput
              value={draft.email}
              aria-label={t("邮箱")}
              onChange={(event) => setDraft({ ...draft, email: event.target.value })}
            />
          </label>
          <label className={styles.field}>
            <span>{t("头像链接")}</span>
            <TextInput
              value={draft.avatar_url ?? ""}
              placeholder="https://…"
              aria-label={t("头像链接")}
              onChange={(event) => setDraft({ ...draft, avatar_url: event.target.value || null })}
            />
          </label>
        </div> : <div className={styles.localText}>
          <strong>{view?.local.display_name ?? "Cursor Local"}</strong>
          <small>{view?.local.email ?? "cursor@ai.com"}</small>
        </div>}
      </div>
      <p className={styles.note}>{t("这个账号不需要登录即可使用 Cursor；名称、邮箱和头像只影响 Cursor 里的本地账号展示。")}</p>
    </TitledCard>

    <TitledCard
      title={<span>{t("官方账号")}</span>}
      action={<div className={styles.actions}>
        <Button
          size="small"
          disabled={busy !== null || active !== "official"}
          onClick={() => void run("capture", async () => {
            const next = await api.captureCursorAccount();
            message(t("已保存当前登录的官方账号。"));
            return next;
          })}
        >{t("保存当前登录")}</Button>
        <Button size="small" disabled={cursorBusy} onClick={() => void appStore.restartCursor()}>{t("重启 Cursor")}</Button>
      </div>}
    >
      {active === "signed_out" && <p className={styles.note}>{t("Cursor 当前未登录。在 Cursor 里登录官方账号后，回到这里点击“保存当前登录”即可加入列表。")}</p>}
      {view && view.official.length === 0
        ? <p className={styles.note}>{t("还没有保存过官方账号。")}</p>
        : view?.official.map((account) => <OfficialRow
          key={account.account_id}
          account={account}
          current={active === "official" && view.active_account_id === account.account_id}
          busy={busy !== null}
          onActivate={() => void run(`activate-${account.account_id}`, async () => {
            const next = await api.activateCursorAccount(account.account_id);
            message(t("已切换账号，重启 Cursor 后生效。"));
            return next;
          })}
          onDelete={() => void run(`delete-${account.account_id}`, async () => {
            const next = await api.deleteCursorAccount(account.account_id);
            message(t("已移除保存的账号；如需恢复，在 Cursor 登录后重新保存。"));
            return next;
          })}
        />)}
    </TitledCard>
  </div>;
  return <PageContent title={t("账号")} sections={[{ key: "accounts", estimatedHeight: 900, content }]} />;
}

function OfficialRow({
  account,
  current,
  busy,
  onActivate,
  onDelete,
}: {
  account: SavedCursorAccount;
  current: boolean;
  busy: boolean;
  onActivate: () => void;
  onDelete: () => void;
}) {
  return <div className={styles.accountRow}>
    <div className={styles.accountMain}>
      <Avatar url={account.avatar_url} name={account.display_name || account.email} />
      <div className={styles.accountText}>
        <div className={styles.accountName}>
          <strong>{account.display_name || account.email}</strong>
          {current && <span className={styles.badge}>{t("当前账号")}</span>}
        </div>
        <small>{account.email}</small>
      </div>
    </div>
    <div className={styles.actions}>
      {!current && <Button size="small" disabled={busy} onClick={onActivate}>{t("切换")}</Button>}
      <button type="button" className={styles.deleteButton} aria-label={t("删除")} disabled={busy} onClick={onDelete}>
        <Icon icon={trashIcon} size="1em" />
      </button>
    </div>
  </div>;
}

function Avatar({ url, name }: { url: string | null; name: string }) {
  if (url) return <img className={styles.avatar} src={url} alt="" referrerPolicy="no-referrer" />;
  const initial = name.trim().charAt(0).toUpperCase() || "?";
  return <span className={styles.avatarFallback}>{initial}</span>;
}
