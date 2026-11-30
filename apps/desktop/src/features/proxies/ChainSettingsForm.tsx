import { useState } from 'react';
import { Button } from '@/ui/Button';
import { TextField } from '@/ui/TextField';
import styles from './ProxiesPage.module.css';

export type ChainEdit =
  | { kind: 'replaceSubscription'; name: string; url: string }
  | { kind: 'addExit'; name: string; port: number; username: string; password: string };

export function ChainSettingsForm({
  kind,
  busy,
  onSave,
  onCancel,
}: {
  kind: ChainEdit['kind'];
  busy: boolean;
  onSave: (edit: ChainEdit) => void;
  onCancel: () => void;
}) {
  const [name, setName] = useState('');
  const [url, setUrl] = useState('');
  const [port, setPort] = useState('80');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const subscription = kind === 'replaceSubscription';
  const valid =
    name.trim() &&
    (subscription
      ? url.trim()
      : username && password && /^\d+$/.test(port) && Number(port) > 0 && Number(port) <= 65535);

  return (
    <form
      className={styles.chainForm}
      onSubmit={(event) => {
        event.preventDefault();
        if (!valid || busy) return;
        onSave(
          subscription
            ? { kind: 'replaceSubscription', name: name.trim(), url: url.trim() }
            : { kind: 'addExit', name: name.trim(), port: Number(port), username, password },
        );
      }}
    >
      <TextField
        label={subscription ? '新机场名称' : '新出口名称'}
        placeholder={subscription ? '给订阅起个名称' : '给这组代理凭据起个名称'}
        maxLength={80}
        value={name}
        onChange={setName}
        isDisabled={busy}
      />
      {subscription ? (
        <TextField
          label="Clash 订阅地址"
          description="粘贴服务商提供的 HTTPS 订阅链接。"
          type="password"
          autoComplete="off"
          value={url}
          onChange={setUrl}
          isDisabled={busy}
        />
      ) : (
        <>
          <p>从 Webshare 后台复制新 IP 对应的 Backbone HTTP 代理凭据。入口为 p.webshare.io。</p>
          <TextField
            label="入口端口"
            inputMode="numeric"
            value={port}
            onChange={setPort}
            isDisabled={busy}
          />
          <TextField
            label="代理用户名"
            autoComplete="off"
            value={username}
            onChange={setUsername}
            isDisabled={busy}
          />
          <TextField
            label="代理密码"
            type="password"
            autoComplete="off"
            value={password}
            onChange={setPassword}
            isDisabled={busy}
          />
        </>
      )}
      <div className={styles.chainActions}>
        <Button type="submit" isDisabled={!valid || busy}>
          {subscription ? '导入新订阅' : '保存新出口'}
        </Button>
        <Button isDisabled={busy} onPress={onCancel}>
          取消
        </Button>
      </div>
    </form>
  );
}
