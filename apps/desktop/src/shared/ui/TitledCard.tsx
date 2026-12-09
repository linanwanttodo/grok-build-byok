import type { ReactNode } from "react";
import { Card } from "./Card";
import { Icon } from "./Icon";
import { chevronDownIcon } from "./icons";
import styles from "./TitledCard.module.scss";

type TitledCardProps = {
  title: ReactNode;
  action?: ReactNode;
  /** Renders the title as a chevron toggle when provided. */
  collapsed?: boolean;
  onToggle?: () => void;
  children: ReactNode;
};

export function TitledCard({ title, action, collapsed, onToggle, children }: TitledCardProps) {
  const collapsible = onToggle !== undefined;
  const isCollapsed = collapsible && collapsed === true;
  return <Card as="section" className={styles.root} data-collapsed={isCollapsed || undefined}>
    <header className={styles.header}>
      {collapsible
        ? <button
            type="button"
            className={styles.toggle}
            aria-expanded={!isCollapsed}
            onClick={onToggle}
          >
            <Icon
              icon={chevronDownIcon}
              size="1.1em"
              className={[styles.chevron, isCollapsed ? styles.chevronCollapsed : ""].filter(Boolean).join(" ")}
            />
            <span className={styles.title}>{title}</span>
          </button>
        : <div className={styles.title}>{title}</div>}
      {action}
    </header>
    {!isCollapsed && <div className={styles.body}>{children}</div>}
  </Card>;
}
