import { Plus, RefreshCw, Route } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useDialogs } from '@/app/dialogs';
import { useInstances, useProxies } from '@/ipc/queries';
import type { ProxyServer } from '@/ipc/types';
import { SkeletonRows } from '@/lib/motion/SkeletonRows';
import { useListMotion } from '@/lib/motion/useListMotion';
import { detectHost, isMac } from '@/lib/platform';
import { Button } from '@/ui/Button';
import { EmptyState } from '@/ui/EmptyState';
import { ListGroup } from '@/ui/List';
import { PageHeader } from '@/ui/PageHeader';
import { PageLayout } from '@/ui/PageLayout';
import { DeleteProxyDialog } from './DeleteProxyDialog';
import styles from './ProxiesPage.module.css';
import { ProxyRow } from './ProxyRow';
import { SubscriptionChain } from './SubscriptionChain';
import { useProxyTests } from './useProxyTests';

export function ProxiesPage() {
  const { t } = useTranslation();
  const dialogs = useDialogs();
  const { data: proxies } = useProxies();
  const { data: instances } = useInstances();
  const tests = useProxyTests();
  const [deleting, setDeleting] = useState<ProxyServer | null>(null);
  const list = proxies ?? [];
  const motion = useListMotion(proxies, (proxy) => proxy.id);
  const accounts = instances ?? [];
  const add = () => dialogs.open({ kind: 'proxyEditor' });

  const actions = (
    <>
      <Button
        icon={<RefreshCw />}
        isPending={tests.isTestingAll}
        onPress={() => void tests.testAll(list)}
      >
        {t('proxies.testAll')}
      </Button>
      <Button variant="primary" icon={<Plus />} onPress={add}>
        {t('proxies.addProxy')}
      </Button>
    </>
  );

  return (
    <PageLayout
      header={
        <PageHeader
          title={t('proxies.title')}
          meta={list.length > 0 ? t('proxies.count', { count: list.length }) : undefined}
          actions={list.length > 0 ? actions : undefined}
        />
      }
    >
      {proxies && isMac() && detectHost() === 'tauri' && <SubscriptionChain proxies={proxies} />}
      {proxies === undefined && <SkeletonRows label={t('common.loading')} lead="dot" />}
      {proxies !== undefined && motion.entries.length === 0 && (
        <EmptyState
          icon={<Route />}
          title={t('proxies.emptyTitle')}
          description={t('proxies.emptyDescription')}
          actions={
            <Button variant="primary" icon={<Plus />} onPress={add}>
              {t('proxies.addProxy')}
            </Button>
          }
        />
      )}
      {motion.entries.length > 0 && (
        <ListGroup className={styles.list} aria-label={t('proxies.list')} {...motion.listProps}>
          {motion.entries.map((entry) => (
            <ProxyRow
              key={entry.key}
              proxy={entry.item}
              users={accounts.filter((view) => view.instance.proxyId === entry.item.id)}
              onTest={tests.test}
              onDelete={setDeleting}
              motion={motion.rowProps(entry)}
            />
          ))}
        </ListGroup>
      )}
      {deleting && (
        <DeleteProxyDialog
          proxy={deleting}
          isOpen
          onOpenChange={(open) => {
            if (!open) setDeleting(null);
          }}
        />
      )}
    </PageLayout>
  );
}
