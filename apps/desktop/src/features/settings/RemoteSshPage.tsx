import { useState } from "react";
import { PageContent } from "../../shell/layout/PageContent";
import { Button } from "../../shared/ui/Button";
import { TitledCard } from "../../shared/ui/TitledCard";
import { RemoteSshHelp } from "../models/RemoteSshHelp";
import styles from "./RemoteSshPage.module.scss";

export function RemoteSshPage() {
  const [helpOpen, setHelpOpen] = useState(false);
  const content = <TitledCard
    title="Remote SSH"
    action={<Button size="small" onClick={() => setHelpOpen(true)}>{t("打开设置指南")}</Button>}
  >
    <div className={styles.row}>
      <div>
        <strong>{t("远程开发连接")}</strong>
        <small>{t("本机代理只作用于本地 Cursor；通过 SSH 远程开发时，需要按指南在远程主机上配置推理路由。")}</small>
      </div>
    </div>
  </TitledCard>;
  return <>
    {helpOpen && <RemoteSshHelp onClose={() => setHelpOpen(false)} />}
    <PageContent
      title="Remote SSH"
      sections={[{ key: "remote-ssh", estimatedHeight: 160, content }]}
    />
  </>;
}