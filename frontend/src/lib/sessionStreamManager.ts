import type { StreamEvent } from './types';
import {
  close as closeGlobalSession,
  refreshSubscriptions as refreshGlobalSubscriptions,
  setKeepAlive as setGlobalKeepAlive,
  subscribe as subscribeGlobal,
  waitForSubscriptions as waitForGlobalSubscriptions,
} from './globalEventStream';

export interface SessionStreamHandlers {
  onEvent: (event: StreamEvent) => void;
  onError?: () => void;
  onOpen?: () => void;
}

/**
 * 会话订阅的统一入口。
 *
 * 实际连接由 `globalEventStream` 维护：一个页面/标签页只有一条
 * `/api/events` 连接，所有会话事件按 `session_id` 分发到这里。
 * 调用方仍然按 sessionId 订阅，不需要关心底层是单会话还是全局连接。
 */
export function subscribe(
  sessionId: string,
  handlers: SessionStreamHandlers,
  options: { keepAlive?: boolean; sinceSeq?: number } = {}
): () => void {
  if (options.keepAlive) setGlobalKeepAlive(sessionId, true);
  const sinceSeq = Number.isFinite(options.sinceSeq) ? Number(options.sinceSeq) : 0;
  // 全局 SSE 建连/重连会补播历史事件。新 prompt 开始前必须过滤掉
  // session_seq <= sinceSeq 的旧事件，尤其是上一轮的 stream_end；
  // 否则旧 stream_end 会把刚启动的新一轮直接 finalize 并取消订阅。
  const filtered: SessionStreamHandlers =
    sinceSeq > 0
      ? {
          onOpen: handlers.onOpen,
          onError: handlers.onError,
          onEvent: (event) => {
            const seq = Number(event.session_seq);
            if (Number.isFinite(seq) && seq > 0 && seq <= sinceSeq) return;
            handlers.onEvent(event);
          },
        }
      : handlers;
  const unsubscribe = subscribeGlobal(sessionId, {
    onEvent: filtered.onEvent,
    onError: filtered.onError,
    onOpen: filtered.onOpen,
  });
  return () => {
    unsubscribe();
    if (options.keepAlive) setGlobalKeepAlive(sessionId, false);
  };
}

export function setKeepAlive(sessionId: string, keepAlive: boolean) {
  setGlobalKeepAlive(sessionId, keepAlive);
}

/** 重新同步所有会话订阅，修复某个会话动态订阅丢失。 */
export function refreshSubscriptions() {
  refreshGlobalSubscriptions();
}

/** 等待当前订阅集合已被后端接收，prompt 启动前可调用。 */
export function waitForSubscriptions(): Promise<void> {
  return waitForGlobalSubscriptions();
}

export function close(sessionId: string) {
  closeGlobalSession(sessionId);
}
