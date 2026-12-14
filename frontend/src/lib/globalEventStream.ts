import { openGlobalStream, updateEventSubscriptions } from './api';
import type { StreamEvent } from './types';

export interface GlobalStreamHandlers {
  onEvent: (event: StreamEvent) => void;
  onOpen?: () => void;
  onError?: () => void;
}

const handlers = new Map<string, Set<GlobalStreamHandlers>>();
const keepAlive = new Set<string>();
const sessionSeqs = new Map<string, number>();
const clientId =
  globalThis.crypto?.randomUUID?.() ||
  `ccweb-tab-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;

let sourceClose: (() => void) | null = null;
let closeTimer: number | undefined;
let lastSeq = 0;
let revision = 0;
let pendingSync: Promise<void> = Promise.resolve();

function sessions(): string[] {
  return [...handlers.keys()];
}

function clearCloseTimer() {
  if (closeTimer) {
    window.clearTimeout(closeTimer);
    closeTimer = undefined;
  }
}

function forEachHandler(fn: (handler: GlobalStreamHandlers) => void) {
  for (const group of handlers.values()) {
    for (const handler of group) fn(handler);
  }
}

function handleEvent(event: StreamEvent) {
  if (event.type === 'connected' || event.type === 'heartbeat') {
    // 全局事件没有 session_id：连接状态/心跳对每个订阅者都有意义。
    forEachHandler((handler) => handler.onEvent(event));
    return;
  }
  if (event.type === 'resync') {
    // 服务端日志过旧时把序号抬到当前值；序号回退时重置为 0 并接受补播。
    const next = typeof event.lastSeq === 'number' ? event.lastSeq : Number(event.lastSeq);
    console.warn('[cc-web][sse] resync', { clientId, lastSeq, serverLastSeq: next });
    lastSeq = Number.isFinite(next) && next >= 0 ? next : 0;
    sessionSeqs.clear();
    forEachHandler((handler) => handler.onError?.());
    return;
  }

  const sessionId = typeof event.session_id === 'string' ? event.session_id : '';
  if (!sessionId) return;
  const group = handlers.get(sessionId);
  if (!group) return;

  const seq = typeof event.seq === 'number' ? event.seq : Number(event.seq);
  if (Number.isFinite(seq)) {
    if (seq <= lastSeq) return;
    lastSeq = seq;
  }

  const sessionSeq = Number(event.session_seq);
  if (Number.isFinite(sessionSeq) && sessionSeq > 0) {
    const previous = sessionSeqs.get(sessionId) ?? 0;
    if (sessionSeq > previous + 1) {
      console.warn('[cc-web][sse] session event gap', {
        sessionId,
        expected: previous + 1,
        actual: sessionSeq,
        type: event.type,
      });
    }
    if (sessionSeq > previous) sessionSeqs.set(sessionId, sessionSeq);
  }
  for (const handler of group) handler.onEvent(event);
}

function ensureConnected() {
  if (sourceClose) return;
  clearCloseTimer();
  console.info('[cc-web][sse] connecting', {
    clientId,
    sessions: sessions().length,
    after: lastSeq,
  });
  sourceClose = openGlobalStream(clientId, sessions(), lastSeq, {
    onOpen: () => {
      console.info('[cc-web][sse] connected', { clientId, lastSeq });
      forEachHandler((handler) => handler.onOpen?.());
    },
    onError: () => {
      console.warn('[cc-web][sse] connection error', { clientId, lastSeq });
      forEachHandler((handler) => handler.onError?.());
    },
    onEvent: handleEvent,
  });
}

function syncSubscriptions(): Promise<void> {
  // 立即发送，尽量缩小“prompt 已开始、后端还没登记订阅”的窗口；
  // revision 保证多个请求乱序到达时，旧集合不会覆盖新集合。
  const nextRevision = ++revision;
  const sessionList = sessions();
  console.info('[cc-web][sse] sync subscriptions', {
    clientId,
    revision: nextRevision,
    sessions: sessionList.length,
  });
  pendingSync = updateEventSubscriptions(clientId, sessionList, nextRevision)
    .then(() => undefined)
    .catch((error) => {
      console.warn('[cc-web][sse] sync subscriptions failed', {
        clientId,
        revision: nextRevision,
        error: error instanceof Error ? error.message : String(error),
      });
    });
  return pendingSync;
}

/** 等待最近一次订阅集合已被后端接收；prompt 启动前调用可避免丢开头事件。 */
export function waitForSubscriptions(): Promise<void> {
  return pendingSync;
}

function scheduleClose() {
  if (handlers.size > 0 || keepAlive.size > 0) return;
  clearCloseTimer();
  closeTimer = window.setTimeout(() => {
    closeTimer = undefined;
    if (handlers.size > 0 || keepAlive.size > 0) return;
    try {
      sourceClose?.();
    } catch {
      /* ignore */
    }
    sourceClose = null;
  }, 30_000);
}

export function subscribe(sessionId: string, handler: GlobalStreamHandlers): () => void {
  let group = handlers.get(sessionId);
  if (!group) {
    group = new Set();
    handlers.set(sessionId, group);
  }
  group.add(handler);
  ensureConnected();
  void syncSubscriptions();
  return () => {
    const current = handlers.get(sessionId);
    if (!current) return;
    current.delete(handler);
    if (current.size === 0) handlers.delete(sessionId);
    void syncSubscriptions();
    scheduleClose();
  };
}

/** 重新把当前完整订阅集合推给后端，用于修复漏掉的动态订阅。 */
export function refreshSubscriptions() {
  void syncSubscriptions();
}

export function setKeepAlive(sessionId: string, enabled: boolean) {
  if (enabled) {
    keepAlive.add(sessionId);
    ensureConnected();
    clearCloseTimer();
    void syncSubscriptions();
  } else {
    keepAlive.delete(sessionId);
    scheduleClose();
  }
}

export function close(sessionId: string) {
  keepAlive.delete(sessionId);
  if (handlers.delete(sessionId)) void syncSubscriptions();
  scheduleClose();
}
