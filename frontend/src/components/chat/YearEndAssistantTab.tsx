import { useCallback, useEffect, useState } from 'react';
import { BookOpen, Download, FileText, RotateCcw } from 'lucide-react';
import { api } from '../../lib/api';
import { useChatStore } from '../../store/chat';
import { Button, ConfirmDialog, Dialog, Spinner } from '../ui';
import { useToast } from '../ui/toast';
import { ChatPanel } from './ChatPanel';
import { YearEndInfoForm } from './YearEndRichText';
import { SessionExportDialog } from './SessionExportDialog';

const SUGGESTIONS = [
  '年结前需要做哪些检查和准备？',
  '期末结转的完整步骤是什么？',
  '年结时常见报错怎么处理？',
  '结账后发现数据不对怎么排查？',
];

/**
 * 年结助手页签：整个页签只有一个固定会话（后端 profile=year_end），
 * 对话上下文由同一个常驻 Claude 进程与持久化会话保持；清空对话后仍复用该会话。
 */
export function YearEndAssistantTab() {
  const toast = useToast();
  const [sessionId, setSessionId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [resetOpen, setResetOpen] = useState(false);
  const [formOpen, setFormOpen] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  const [resetting, setResetting] = useState(false);
  const view = useChatStore((state) => (sessionId ? state.views[sessionId] : undefined));
  const loadSession = useChatStore((state) => state.loadSession);
  const streaming = view?.streaming ?? false;
  const hasMessages = Boolean(view?.messages.length || view?.liveBlocks.length);

  const openSession = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await api.yearEnd.session();
      if (!result.success || !result.sessionId) {
        throw new Error(result.error || '创建年结助手会话失败');
      }
      setSessionId(result.sessionId);
    } catch (err) {
      setError(err instanceof Error ? err.message : '创建年结助手会话失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void openSession();
  }, [openSession]);

  // 打开页签时加载历史消息；如果后端仍在生成，接上当前会话的流。
  useEffect(() => {
    if (!sessionId) return;
    let cancelled = false;
    (async () => {
      await loadSession(sessionId, { silent: true }).catch(() => {});
      if (cancelled) return;
      try {
        const state = await api.agent.state(sessionId);
        if (state.state?.isStreaming) {
          useChatStore.getState().attachStream(sessionId, true);
        }
      } catch {
        /* 状态查询失败时保持已加载的历史消息 */
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [sessionId, loadSession]);

  const resetConversation = async () => {
    setResetting(true);
    try {
      const result = await api.yearEnd.reset();
      if (!result.success) throw new Error(result.error || '清空对话失败');
      const id = result.sessionId || sessionId;
      if (id) {
        await loadSession(id, { silent: true });
      }
      setResetOpen(false);
      toast.success('已开始新的年结对话');
    } catch (err) {
      toast.error(err instanceof Error ? err.message : '清空对话失败');
    } finally {
      setResetting(false);
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2">
        <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-xl border border-accent/25 bg-accent-soft text-accent">
          <BookOpen size={16} />
        </div>
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span className="text-[14px] font-semibold text-ink">年结助手</span>
            <span className="badge badge-accent">年结知识库</span>
          </div>
          <div className="truncate text-[11px] text-ink-3">
            我是年结助手，基于年结知识库解答年度结账、期末结转、期初初始化等问题
          </div>
        </div>
        <div className="flex-1" />
        {sessionId && (
          <Button
            size="sm"
            icon={<Download size={13} />}
            onClick={() => setExportOpen(true)}
            title="导出年结助手会话为 .ccwebsession.zip"
          >
            导出会话
          </Button>
        )}
        {sessionId && (
          <Button
            size="sm"
            icon={<FileText size={13} />}
            variant={hasMessages ? 'default' : 'primary'}
            onClick={() => setFormOpen(true)}
            title="填写产品版本，并可勾选启用代码逻辑加强分析"
          >
            补充年结信息
          </Button>
        )}
        {sessionId && (hasMessages || streaming) && (
          <Button
            size="sm"
            icon={<RotateCcw size={13} />}
            disabled={streaming || resetting}
            onClick={() => setResetOpen(true)}
            title={streaming ? '回答完成后可清空对话' : '清空当前对话内容，开始新话题'}
          >
            新对话
          </Button>
        )}
      </div>

      {loading ? (
        <div className="flex flex-1 items-center justify-center">
          <Spinner size={22} />
        </div>
      ) : error || !sessionId ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
          <div className="text-[13px] font-medium text-ink">年结助手暂时无法打开</div>
          <div className="max-w-md text-[12px] leading-5 text-ink-3">{error || '未获取到会话'}</div>
          <Button size="sm" onClick={() => void openSession()}>
            重试
          </Button>
        </div>
      ) : (
        <ChatPanel
          sessionId={sessionId}
          showHeader={false}
          emptyTitle="你好，我是年结助手"
          emptyDescription="我可以帮你解答年结相关问题。回答会优先检索年结知识库；填写产品版本后，还可以启用代码逻辑加强分析，我会结合产品源码给出更准确的操作步骤。"
          suggestions={SUGGESTIONS}
          placeholder="请输入年结问题，Enter 发送，Shift + Enter 换行"
        />
      )}

      <Dialog
        open={formOpen}
        onClose={() => setFormOpen(false)}
        title="补充年结信息"
        width="max-w-xl"
        footer={
          <Button variant="ghost" onClick={() => setFormOpen(false)}>
            关闭
          </Button>
        }
      >
        {sessionId && (
          <YearEndInfoForm sessionId={sessionId} onSubmitted={() => setFormOpen(false)} />
        )}
      </Dialog>

      <SessionExportDialog
        open={exportOpen}
        sessionId={sessionId}
        sessionName="年结助手"
        artifactDir={view?.artifactDir || undefined}
        onClose={() => setExportOpen(false)}
      />

      <ConfirmDialog
        open={resetOpen}
        onClose={() => {
          if (!resetting) setResetOpen(false);
        }}
        onConfirm={() => void resetConversation()}
        title="开始新的年结对话"
        description="将清空当前年结助手的对话记录与上下文，之后仍使用同一个年结助手会话。"
        confirmText="清空并开始"
        danger
        loading={resetting}
      />
    </div>
  );
}
