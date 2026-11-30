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
