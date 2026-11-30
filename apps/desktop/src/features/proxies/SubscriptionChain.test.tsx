import { invoke } from '@tauri-apps/api/core';
import { screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { ProxyServer } from '@/ipc/types';
import { renderWithProviders } from '@/test/renderWithProviders';
import { SubscriptionChain } from './SubscriptionChain';

vi.mock('@tauri-apps/api/core', async (load) => ({
  ...(await load<typeof import('@tauri-apps/api/core')>()),
  invoke: vi.fn(),
}));

afterEach(() => {
  localStorage.removeItem('cm:subscription-chain');
  vi.mocked(invoke).mockReset();
});

it('requires a new choice when refresh removes the applied relay', async () => {
  const exit = 'Webshare';
  localStorage.setItem(
    'cm:subscription-chain',
    JSON.stringify({ id: 'chain', relay: 'Tokyo', exit }),
  );
  const proxy = { id: 'chain' } as ProxyServer;
  const catalog = (name: string) => ({
    exits: [exit],
    relays: [{ name, transport: 'reality', supported: true }],
  });
  vi.mocked(invoke)
    .mockResolvedValueOnce(catalog('Tokyo'))
    .mockResolvedValueOnce(catalog('Singapore'));
  const { user } = renderWithProviders(<SubscriptionChain proxies={[proxy]} />);
  await user.click(await screen.findByRole('button', { name: 'Clash 订阅代理链' }));
  expect(await screen.findByRole('button', { name: '应用代理链' })).toBeEnabled();
  await user.click(screen.getByRole('button', { name: '刷新订阅' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('请重新选择');
  expect(screen.getByRole('button', { name: '应用代理链' })).toBeDisabled();
  expect(vi.mocked(invoke).mock.calls.map((c) => c[1])).toEqual([
    { action: { kind: 'list' } },
    { action: { kind: 'refresh' } },
  ]);
});

const current = {
  exits: ['Webshare'],
  relays: [{ name: 'Tokyo', transport: 'reality', supported: true }],
};

function existingChain() {
  localStorage.setItem(
    'cm:subscription-chain',
    JSON.stringify({ id: 'chain', relay: 'Tokyo', exit: 'Webshare' }),
  );
  return renderWithProviders(<SubscriptionChain proxies={[{ id: 'chain' } as ProxyServer]} />);
}

it('keeps the active chain on download error and requires a relay choice even if names overlap', async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce(current)
    .mockRejectedValueOnce(new Error('订阅下载失败'))
    .mockResolvedValueOnce({ ...current, source: '新机场' });
  const { user } = existingChain();
  await user.click(await screen.findByRole('button', { name: 'Clash 订阅代理链' }));
  await user.click(await screen.findByRole('button', { name: '更换机场订阅' }));
  await user.type(screen.getByLabelText('新机场名称'), '新机场');
  await user.type(screen.getByLabelText('Clash 订阅地址'), 'https://subscription.example/clash');
  await user.click(screen.getByRole('button', { name: '导入新订阅' }));
  expect(await screen.findByRole('status')).toHaveTextContent('订阅下载失败');
  await user.click(screen.getByRole('button', { name: '导入新订阅' }));
  expect(await screen.findByText('机场订阅：新机场')).toBeVisible();
  expect(screen.getByRole('button', { name: '应用代理链' })).toBeDisabled();
  expect(JSON.parse(localStorage.getItem('cm:subscription-chain') ?? 'null')).toEqual({
    id: 'chain',
    relay: 'Tokyo',
    exit: 'Webshare',
  });
});

it('selects the new exit and applies it to the existing account proxy only on request', async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce(current)
    .mockResolvedValueOnce({ ...current, exits: ['Webshare', 'New'] })
    .mockResolvedValueOnce({ id: 'chain' });
  const { user } = existingChain();
  await user.click(await screen.findByRole('button', { name: 'Clash 订阅代理链' }));
  await user.click(await screen.findByRole('button', { name: '添加 Webshare 出口' }));
  await user.type(screen.getByLabelText('新出口名称'), 'New');
  await user.type(screen.getByLabelText('代理用户名'), 'unit');
  await user.type(screen.getByLabelText('代理密码'), crypto.randomUUID());
  await user.click(screen.getByRole('button', { name: '保存新出口' }));
  expect(await screen.findByRole('status')).toHaveTextContent('已选中新出口');
  expect(vi.mocked(invoke)).toHaveBeenCalledTimes(2);
  expect(JSON.parse(localStorage.getItem('cm:subscription-chain') ?? 'null').exit).toBe('Webshare');
  await user.click(screen.getByRole('button', { name: '应用代理链' }));
  expect(invoke).toHaveBeenLastCalledWith('subscription_chain', {
    action: { kind: 'apply', id: 'chain', relay: 'Tokyo', exit: 'New' },
  });
});
