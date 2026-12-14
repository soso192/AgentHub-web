import { useEffect, useMemo, useState } from 'react';
import { useNavigate, useSearchParams } from 'react-router-dom';
import {
  ArrowLeft,
  Download,
  FileText,
  MessageSquare,
  Square,
} from 'lucide-react';
import { AppShell, SidebarToggle } from '../components/layout/AppShell';
import { Markdown } from '../components/Markdown';
import { Button } from '../components/ui';
import { useToast } from '../components/ui/toast';
import { api } from '../lib/api';
import { normalizeCoverage } from '../lib/coverage';
import type { CodeReviewComment, CodeReviewRun } from '../lib/types';
import { relativeTime } from '../lib/utils';
import { useCodeReviewStore } from '../store/codeReview';

const TARGET_LABELS: Record<string, string> = {
  workspace: '工作区改动',
  commit: '单次提交',
  commits: '多提交勾选',
  range: '提交范围',
  author: '按作者',
  requirement: '按需求号/关键字',
  since_tag: '自 tag 之后',
  compare: '对比两次审查',
  pr: 'PR / MR',
  time_range: '时间范围',
  recent: '最近 N 天',
  staged: '已暂存改动',
  unstaged: '未暂存改动',
  untracked: '未跟踪文件',
  branch: '分支对比',
  since_last_review: '自上次审查之后',
  files: '指定文件/通配符',
  directory_time: '目录+时间过滤',
  directory: '目录',
  patch: '补丁包',
};

interface RawMessage {
  role?: string;
  content?: string;
  timestamp?: number;
  content_blocks?: Array<Record<string, unknown>>;
}

const SEVERITY_LABEL: Record<string, string> = {
  critical: '严重',
  high: '高',
  medium: '中',
  low: '低',
};

const SEVERITY_TONE: Record<string, string> = {
  critical: 'badge-danger',
  high: 'badge-warning',
  medium: 'badge-accent',
  low: 'badge-muted',
};

function severityOf(comment: CodeReviewComment): string {
  return String(comment.severity || 'medium').toLowerCase();
}

function categoryLabel(category?: string): string {
  const map: Record<string, string> = {
    bug: '缺陷',
    security: '安全',
    performance: '性能',
    maintainability: '可维护性',
    test: '测试',
    style: '风格',
    documentation: '文档',
    other: '其他',
  };
  return map[String(category || '').toLowerCase()] || category || '—';
}

function statusLabel(run: CodeReviewRun): string {
  switch (run.status) {
    case 'running':
      return '审查中';
    case 'completed':
      return '已完成';
    case 'partial':
      return '部分完成';
    case 'failed':
      return '失败';
    case 'cancelled':
      return '已取消';
    default:
      return run.status;
  }
}

function messageText(message: RawMessage): string {
  const parts: string[] = [];
  if (message.content) parts.push(message.content);
  for (const block of message.content_blocks || []) {
    const type = String(block.type || '');
    if (type === 'text' && typeof block.text === 'string') parts.push(block.text);
    if (type === 'thinking' && typeof block.thinking === 'string') parts.push(block.thinking);
    if (type === 'tool_call') parts.push(`工具调用：${String(block.name || block.tool || '')}`);
    if (type === 'tool_result') parts.push('工具结果：' + JSON.stringify(block.result ?? '').slice(0, 4000));
  }
  return parts.join('\n').trim();
}

export function CodeReviewRunPage() {
  const navigate = useNavigate();
  const toast = useToast();
  const [searchParams] = useSearchParams();
  const runId = searchParams.get('run_id') || '';
  const runs = useCodeReviewStore((state) => state.runs);
  const load = useCodeReviewStore((state) => state.load);
  const refreshOne = useCodeReviewStore((state) => state.refreshOne);
  const cancel = useCodeReviewStore((state) => state.cancel);
  const streaming = useCodeReviewStore((state) => state.streaming);
  const [view, setView] = useState<'report' | 'session'>('report');
  const [messages, setMessages] = useState<RawMessage[]>([]);
  const [loadingSession, setLoadingSession] = useState(false);
  const [loading, setLoading] = useState(true);

  const run = useMemo(() => runs.find((item) => item.id === runId), [runs, runId]);

  useEffect(() => {
    if (!runId) {
      setLoading(false);
      return;
    }
    setLoading(true);
    load()
      .then(() => refreshOne(runId).catch(() => null))
      .finally(() => setLoading(false));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runId]);

  useEffect(() => {
    if (view !== 'session' || !run?.session_id) return;
    let cancelled = false;
    setLoadingSession(true);
    api.codeReview
      .session(run.id)
      .then((result) => {
        if (!cancelled) setMessages((result.messages || []) as RawMessage[]);
      })
      .catch((error) => {
        if (!cancelled) toast.error(error instanceof Error ? error.message : '读取会话失败');
      })
      .finally(() => {
        if (!cancelled) setLoadingSession(false);
      });
    return () => {
      cancelled = true;
    };
  }, [view, run?.id, run?.session_id, toast]);

  const comments = useMemo(() => {
    const list = [...(run?.comments || [])];
    const rank: Record<string, number> = { critical: 0, high: 1, medium: 2, low: 3 };
    list.sort((a, b) => (rank[severityOf(a)] ?? 9) - (rank[severityOf(b)] ?? 9));
    return list;
  }, [run?.comments]);

  const summary = run?.summary || {};
  const counts = summary.counts || {};
  const coverageRate =
    normalizeCoverage(summary.coverage_rate) ??
    (Number(summary.total_files) > 0
      ? Math.min(1, Math.max(0, Number(summary.reviewed_files) / Number(summary.total_files)))
      : null);
  const totalComments = comments.length || Object.values(counts).reduce((sum, value) => sum + Number(value || 0), 0);
  const conclusion =
    run?.conclusion ||
    summary.conclusion ||
    (run?.error
      ? run.error
      : totalComments
        ? `发现 ${totalComments} 条问题，请结合问题清单复核。`
        : '未发现需要报告的问题。');

  if (!runId || (loading && !run)) {
    return <div className="p-8 text-[13px] text-ink-3">加载中…</div>;
  }

  if (!run) {
    return (
      <div className="space-y-3 p-8">
        <div className="text-[14px] font-semibold text-ink">审查记录不存在</div>
        <Button icon={<ArrowLeft size={14} />} onClick={() => navigate('/?tab=review')}>
          返回代码审查
        </Button>
      </div>
    );
  }

  return (
    <AppShell
      nav={[
        {
          key: 'review',
          label: '代码审查',
          icon: <FileText size={15} />,
          active: true,
          onClick: () => navigate('/?tab=review'),
        },
        {
          key: 'chat',
          label: '聊天',
          icon: <MessageSquare size={15} />,
          onClick: () => navigate('/chat.html'),
        },
      ]}
      showSessions
      showFiles={false}
    >
      <div className="flex items-center gap-2 border-b border-line px-3 py-2">
        <SidebarToggle />
        <Button size="sm" variant="ghost" icon={<ArrowLeft size={14} />} onClick={() => navigate('/?tab=review')}>
          返回
        </Button>
        <span className="text-[14px] font-semibold text-ink">代码审查详情</span>
        <span className="badge badge-muted">{statusLabel(run)}</span>
        {streaming[run.id] && (
          <span className="badge badge-success">
            <span className="live-dot" /> LIVE
          </span>
        )}
        <div className="flex-1" />
        {run.session_id && (
          <Button
            size="sm"
            icon={<MessageSquare size={13} />}
            onClick={() => navigate(`/chat.html?session=${encodeURIComponent(run.session_id!)}`)}
          >
            在聊天页打开
          </Button>
        )}
        <Button
          size="sm"
          icon={<Download size={13} />}
          onClick={() => window.open(api.codeReview.xlsxUrl(run.id), '_blank')}
        >
          导出 Excel
        </Button>
        {(run.status === 'running' || streaming[run.id]) && (
          <Button
            size="sm"
            variant="danger"
            icon={<Square size={12} />}
            onClick={() => void cancel(run.id)}
          >
            取消
          </Button>
        )}
      </div>

      <div className="scroll-area min-h-0 flex-1 p-4">
        <div className="mb-3 flex items-center gap-1 rounded-lg border border-line bg-surface-2 p-1 text-[12px]">
          {[
            ['report', '审查报告'],
            ['session', '会话记录'],
          ].map(([key, label]) => (
            <button
              key={key}
              type="button"
              onClick={() => setView(key as 'report' | 'session')}
              className={`rounded-md px-3 py-1.5 ${
                view === key ? 'bg-surface text-ink shadow-sm' : 'text-ink-3 hover:text-ink'
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        {view === 'report' ? (
          <div className="space-y-3">
            <div className="panel p-4">
              <div className="text-[15px] font-semibold text-ink">{run.title}</div>
              <div className="mt-2 grid grid-cols-2 gap-1.5 text-[11.5px] sm:grid-cols-4">
                {[
                  ['工程', run.project_name || run.project_dir],
                  ['对象', TARGET_LABELS[run.target_type] || run.target_type],
                  ['创建时间', relativeTime(run.created_at)],
                  ['模型', String(run.execution?.model || '—')],
                ].map(([label, value]) => (
                  <div key={String(label)} className="flex gap-1.5">
                    <span className="shrink-0 text-ink-3">{String(label)}：</span>
                    <span className="min-w-0 break-all text-ink-2">{String(value || '—')}</span>
                  </div>
                ))}
              </div>
            </div>

            <div className="grid grid-cols-2 gap-3 lg:grid-cols-5">
              {[
                ['文件总数', summary.total_files ?? '—'],
                ['已审查', summary.reviewed_files ?? '—'],
                ['覆盖率', coverageRate != null ? `${(coverageRate * 100).toFixed(1)}%` : '—'],
                ['问题总数', totalComments],
                ['严重 / 高', `${Number(counts.critical || 0)} / ${Number(counts.high || 0)}`],
              ].map(([label, value]) => (
                <div key={String(label)} className="panel p-3">
                  <div className="text-[11px] text-ink-3">{String(label)}</div>
                  <div className="mt-1 text-[18px] font-semibold text-ink">{String(value)}</div>
                </div>
              ))}
            </div>

            <div className="panel p-4">
              <div className="mb-1 text-[12px] font-medium text-ink-3">结论</div>
              <div className="text-[13px] leading-6 text-ink-2">{conclusion}</div>
              {run.error && <div className="mt-2 text-[12px] text-danger">{run.error}</div>}
            </div>

            <div className="panel overflow-hidden">
              <div className="border-b border-line px-4 py-3 text-[12.5px] font-medium text-ink">
                问题清单（{comments.length}）
              </div>
              {comments.length === 0 ? (
                <div className="px-4 py-8 text-center text-[12.5px] text-ink-3">未发现需要报告的问题</div>
              ) : (
                <div className="divide-y divide-line">
                  {comments.map((comment, index) => {
                    const severity = severityOf(comment);
                    return (
                      <div key={`${comment.path}-${comment.start_line}-${index}`} className="p-4">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className={`badge ${SEVERITY_TONE[severity] || 'badge-muted'}`}>
                            {SEVERITY_LABEL[severity] || severity}
                          </span>
                          <span className="badge badge-muted">{categoryLabel(comment.category)}</span>
                          <span className="font-mono text-[11.5px] text-ink-2">
                            {comment.path}
                            {comment.start_line ? `:${comment.start_line}` : ''}
                            {comment.end_line && comment.end_line !== comment.start_line
                              ? `-${comment.end_line}`
                              : ''}
                          </span>
                          {comment.author && (
                            <span className="text-[11px] text-ink-3">提交人：{comment.author}</span>
                          )}
                          {comment.commit && (
                            <span className="font-mono text-[11px] text-ink-3">
                              提交：{comment.commit}
                            </span>
                          )}
                          {comment.confidence != null && (
                            <span className="text-[11px] text-ink-3">
                              置信度 {Number(comment.confidence).toFixed(2)}
                            </span>
                          )}
                        </div>
                        <div className="mt-2 text-[13px] leading-6 text-ink-2">{comment.content}</div>
                        {comment.existing_code && (
                          <pre className="mt-2 overflow-auto rounded-lg bg-surface-2 p-3 text-[11.5px] text-ink-2">
                            {comment.existing_code}
                          </pre>
                        )}
                        {comment.suggestion_code && (
                          <div className="mt-2">
                            <div className="mb-1 text-[11px] text-ink-3">修改建议</div>
                            <pre className="overflow-auto rounded-lg bg-surface-2 p-3 text-[11.5px] text-ink-2">
                              {comment.suggestion_code}
                            </pre>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>

            {Boolean(run.skipped?.length) && (
              <div className="panel overflow-hidden">
                <div className="border-b border-line px-4 py-3 text-[12.5px] font-medium text-ink">
                  未覆盖文件（{run.skipped?.length}）
                </div>
                <div className="divide-y divide-line">
                  {(run.skipped || []).map((item, index) => (
                    <div key={index} className="flex flex-wrap gap-2 px-4 py-2 text-[12px]">
                      <span className="font-mono text-ink-2">{String(item.path || '')}</span>
                      <span className="text-ink-3">{String(item.reason || '')}</span>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {Boolean(run.behavior_changes?.length) && (
              <div className="panel overflow-hidden">
                <div className="border-b border-line px-4 py-3 text-[12.5px] font-medium text-ink">
                  行为影响（{run.behavior_changes?.length}）
                </div>
                <div className="divide-y divide-line">
                  {(run.behavior_changes || []).map((item, index) => (
                    <div key={index} className="px-4 py-3 text-[12.5px] text-ink-2">
                      <div>{String(item.description || '')}</div>
                      {Boolean(item.location) && (
                        <div className="mt-1 text-[11.5px] text-ink-3">位置：{String(item.location)}</div>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        ) : (
          <div className="panel p-4">
            <div className="mb-3 flex items-center gap-2">
              <div className="text-[12.5px] font-medium text-ink">会话记录</div>
              <div className="flex-1" />
              {run.session_id && (
                <Button
                  size="sm"
                  onClick={() => navigate(`/chat.html?session=${encodeURIComponent(run.session_id!)}`)}
                >
                  在聊天页打开
                </Button>
              )}
            </div>
            {loadingSession ? (
              <div className="py-8 text-center text-[12.5px] text-ink-3">加载会话…</div>
            ) : messages.length === 0 ? (
              <div className="py-8 text-center text-[12.5px] text-ink-3">暂无可显示的会话消息</div>
            ) : (
              <div className="space-y-3">
                {messages.map((message, index) => {
                  const text = messageText(message);
                  if (!text) return null;
                  const isUser = message.role === 'user';
                  return (
                    <div
                      key={index}
                      className={`rounded-xl border px-4 py-3 ${
                        isUser ? 'border-line bg-surface-2' : 'border-line bg-surface'
                      }`}
                    >
                      <div className="mb-1 text-[11px] font-medium text-ink-3">
                        {isUser ? '你' : 'Claude Code'}
                      </div>
                      <Markdown text={text} className="text-[13px] leading-6" />
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </div>
    </AppShell>
  );
}
