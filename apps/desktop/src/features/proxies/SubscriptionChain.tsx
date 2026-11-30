import { invoke } from '@tauri-apps/api/core';
import { useState } from 'react';
import { toApiError } from '@/ipc/errors';
import type { ProxyServer } from '@/ipc/types';
import { Button } from '@/ui/Button';
import { Select, SelectItem } from '@/ui/Select';
import { TextField } from '@/ui/TextField';
import { type ChainEdit, ChainSettingsForm } from './ChainSettingsForm';
import styles from './ProxiesPage.module.css';

interface Catalog {
  source?: string | null;
  relays: { name: string; transport: string | null; supported: boolean }[];
  exits: string[];
}
interface Selection {
  id: string;
  relay: string;
  exit: string;
}

const key = 'cm:subscription-chain';
function lastSelection(): Selection | null {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? 'null');
    return value && ['id', 'relay', 'exit'].every((k) => typeof value[k] === 'string')
      ? value
      : null;
  } catch {
    return null;
  }
}

const call = <T,>(action: object) => invoke<T>('subscription_chain', { action });

export function SubscriptionChain({ proxies }: { proxies: ProxyServer[] }) {
  const [open, setOpen] = useState(false);
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [editor, setEditor] = useState<ChainEdit['kind'] | null>(null);
  const [profile, setProfile] = useState('赔钱机场');
  const [saved, setSaved] = useState(lastSelection);
  const [relay, setRelay] = useState(saved?.relay ?? '');
  const [exit, setExit] = useState(saved?.exit ?? '');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  const existing = proxies.find((p) => p.id === saved?.id);
  const selected = catalog?.relays.find((r) => r.name === relay && r.supported);
  const missing =
    existing && catalog && !catalog.relays.some((r) => r.name === saved?.relay && r.supported);

  async function run(work: () => Promise<void>) {
    setBusy(true);
    setMessage('');
    try {
      await work();
    } catch (error) {
      setMessage(toApiError(error).message);
    } finally {
      setBusy(false);
    }
  }

  async function load(action: object) {
    const next = await call<Catalog | null>(action);
    setCatalog(next);
    if (!next?.exits.includes(exit)) setExit(next?.exits[0] ?? '');
    if (!next?.relays.some((r) => r.name === relay && r.supported)) setRelay('');
  }

  async function apply() {
    const proxy = await call<ProxyServer>({ kind: 'apply', id: existing?.id ?? null, relay, exit });
    const selection = { id: proxy.id, relay, exit };
    setSaved(selection);
    localStorage.setItem(key, JSON.stringify(selection));
    setMessage('已应用。点下方「订阅代理链」旁的测试按钮可查看出口 IP。');
  }

  return (
    <section className={styles.chain}>
      <Button
        isDisabled={busy}
        aria-expanded={open}
        onPress={() => {
          setOpen(!open);
          setEditor(null);
          if (!open) void run(() => load({ kind: 'list' }));
        }}
      >
        Clash 订阅代理链
      </Button>
      {open && (
        <>
          {catalog ? (
            <>
              {catalog.source && <p>机场订阅：{catalog.source}</p>}
              <div className={styles.chainActions}>
                <Button
                  isDisabled={busy}
                  onPress={() => {
                    setMessage('');
                    setEditor('replaceSubscription');
                  }}
                >
                  更换机场订阅
                </Button>
                <Button
                  isDisabled={busy}
                  onPress={() => {
                    setMessage('');
                    setEditor('addExit');
                  }}
                >
                  添加 Webshare 出口
                </Button>
              </div>
              {editor && (
                <ChainSettingsForm
                  key={editor}
                  kind={editor}
                  busy={busy}
                  onCancel={() => {
                    setEditor(null);
                    setMessage('');
                  }}
                  onSave={(edit) =>
                    void run(async () => {
                      await load(edit);
                      if (edit.kind === 'replaceSubscription') {
                        setRelay('');
                        setMessage('已导入新订阅。请选择中转，再点「应用代理链」。');
                      } else {
                        setExit(edit.name);
                        setMessage('已选中新出口。点「应用代理链」后生效。');
                      }
                      setEditor(null);
                    })
                  }
                />
              )}
              <Select
                label={`机场中转（${catalog.relays.length} 个节点）`}
                value={selected?.name ?? null}
                onChange={setRelay}
                placeholder="选择中转节点"
                isDisabled={busy}
              >
                {catalog.relays.map((r) => (
                  <SelectItem
                    key={r.name}
                    id={r.name}
                    isDisabled={!r.supported}
                    detail={
                      r.supported ? (r.transport === 'tls' ? 'WS + TLS' : 'REALITY') : '暂不支持'
                    }
                  >
                    {r.name}
                  </SelectItem>
                ))}
              </Select>
              <Select
                label="固定最终出口"
                value={exit || null}
                onChange={setExit}
                isDisabled={busy}
              >
                {catalog.exits.map((e) => (
                  <SelectItem key={e} id={e}>
                    {e}
                  </SelectItem>
                ))}
              </Select>
              {missing && (
                <p role="alert">已应用的中转已从订阅移除或不再支持，请重新选择并应用。</p>
              )}
              {existing && saved && (
                <p>
                  上次应用：{saved.relay} → {saved.exit}
                </p>
              )}
              <div className={styles.chainActions}>
                <Button isDisabled={busy} onPress={() => void run(() => load({ kind: 'refresh' }))}>
                  刷新订阅
                </Button>
                <Button
                  variant="primary"
                  isDisabled={busy || !!editor || !selected || !exit}
                  onPress={() => void run(apply)}
                >
                  应用代理链
                </Button>
              </div>
            </>
          ) : (
            <>
              <TextField
                label="Clash Verge 订阅名称"
                value={profile}
                onChange={setProfile}
                isDisabled={busy}
              />
              <Button
                isDisabled={busy || !profile.trim()}
                onPress={() => void run(() => load({ kind: 'import', profile: profile.trim() }))}
              >
                从本机导入订阅和 Webshare 出口
              </Button>
            </>
          )}
          {message && <p role="status">{message}</p>}
        </>
      )}
    </section>
  );
}
