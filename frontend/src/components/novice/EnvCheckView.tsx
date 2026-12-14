import { useEffect, useState, type ReactNode } from 'react';
import { AlertTriangle, CheckCircle2, Copy, RefreshCw, XCircle } from 'lucide-react';
import { api } from '../../lib/api';
import type { ClaudeRuntimeInfo, EnvCheckItem } from '../../lib/types';
import { Button, Spinner } from '../ui';
import { useToast } from '../ui/toast';

type CheckResult = {
  claude: ClaudeRuntimeInfo;
  python: EnvCheckItem;
  git_bash: EnvCheckItem & { path?: string };
};

function claudeTone(claude: ClaudeRuntimeInfo): 'ok' | 'warning' | 'error' {
  if (!claude.ok) return 'error';
  return (claude.warnings?.length ?? 0) > 0 ? 'warning' : 'ok';
}

function CapabilityChip({ label, enabled }: { label: string; enabled: boolean }) {
  return (
    <span
      className={`inline-flex items-center rounded-md px-1.5 py-0.5 text-[11px] ${
        enabled ? 'bg-success-soft text-success' : 'bg-surface-2 text-ink-3 line-through'
      }`}
    >
      {label}
    </span>
  );
}

function Symptom({ label, value }: { label: string; value: ReactNode }) {
  return (
    <>
      <dt className="text-ink-3">{label}</dt>
      <dd className="min-w-0 break-all text-ink-2">{value}</dd>
    </>
  );
}

export function EnvCheckView({ embedded = false }: { embedded?: boolean }) {
  const toast = useToast();
  const [loading, setLoading] = useState(false);
  const [result, setResult] = useState<CheckResult | null>(null);

  const run = async (forceRefresh = false) => {
    setLoading(true);
    try {
      if (forceRefresh) {
        // 强制重新探测 Claude：安装/升级后无需重启客户端。
        try {
          await api.refreshClaudeRuntime();
        } catch {
          // 刷新失败不阻塞页面，后续 envCheck 会展示结构化错误。
        }
      }
      const data = await api.envCheck();
      if (!data.success) throw new Error('检查失败');
      setResult(data);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '环境检查失败');
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void run();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const copyDiagnostics = async () => {
    if (!result) return;
    try {
      await navigator.clipboard.writeText(JSON.stringify(result, null, 2));
      toast.success('诊断信息已复制');
    } catch {
      toast.error('复制失败，请检查浏览器剪贴板权限');
    }
  };

  const genericItems: Array<{ key: string; title: string; item?: EnvCheckItem }> = result
    ? [
        { key: 'python', title: 'Python', item: result.python },
        { key: 'git_bash', title: 'Git Bash / Bash', item: result.git_bash },
      ]
    : [];

  const claude = result?.claude;
  const tone = claude ? claudeTone(claude) : 'error';

  return (
    <div className={embedded ? '' : 'mx-auto max-w-3xl'}>
      <div className={embedded ? 'mb-3 flex items-center justify-between gap-3' : 'mb-4 flex items-center justify-between'}>
        <div>
          {!embedded && <h1 className="text-[18px] font-semibold text-ink">环境检查</h1>}
          <p className={embedded ? 'text-[12px] text-ink-3' : 'mt-1 text-[12.5px] text-ink-3'}>
            检查本机运行智能开发所需的 Claude、Python、Git Bash 等依赖。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <Button
            variant="ghost"
            icon={<Copy size={14} />}
            onClick={copyDiagnostics}
            disabled={!result || loading}
          >
            复制诊断
          </Button>
          <Button icon={<RefreshCw size={14} />} loading={loading} onClick={() => run(true)}>
            重新检测
          </Button>
        </div>
      </div>

      {!result && loading ? (
        <div className="flex items-center justify-center gap-2 py-16 text-[12.5px] text-ink-3">
          <Spinner size={16} /> 正在检查本机环境…
        </div>
      ) : result ? (
        <div className="space-y-2">
          {/* Claude Code：完整诊断 */}
          <div
            className={`rounded-xl border p-4 ${
              tone === 'ok'
                ? 'border-success/25 bg-success-soft/30'
                : tone === 'warning'
                  ? 'border-warning/30 bg-warning/5'
                  : 'border-danger/25 bg-danger-soft/30'
            }`}
          >
            <div className="flex items-start gap-3">
              <span
                className={
                  tone === 'ok' ? 'mt-0.5 text-success' : tone === 'warning' ? 'mt-0.5 text-warning' : 'mt-0.5 text-danger'
                }
              >
                {tone === 'ok' ? (
                  <CheckCircle2 size={17} />
                ) : tone === 'warning' ? (
                  <AlertTriangle size={17} />
                ) : (
                  <XCircle size={17} />
                )}
              </span>
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="text-[13.5px] font-medium text-ink">Claude Code CLI</span>
                  <span
                    className={`badge ${
                      tone === 'ok' ? 'badge-success' : tone === 'warning' ? 'badge-warning' : 'badge-danger'
                    }`}
                  >
                    {tone === 'ok' ? '正常' : tone === 'warning' ? '警告' : '错误'}
                  </span>
                </div>
                <div className="mt-1 break-all text-[12px] leading-5 text-ink-2">{claude?.detail}</div>

                {claude?.ok && (
                  <dl className="mt-2 grid grid-cols-[76px_1fr] gap-x-3 gap-y-1 text-[12px] leading-5">
                    <Symptom label="路径" value={claude.path || claude.display || '—'} />
                    <Symptom
                      label="版本"
                      value={
                        claude.version ? (
                          <>
                            {claude.version}
                            {claude.version_raw && claude.version_raw !== claude.version && (
                              <span className="text-ink-3">（{claude.version_raw}）</span>
                            )}
                          </>
                        ) : (
                          '—'
                        )
                      }
                    />
                    <Symptom label="来源" value={claude.source_label || claude.source || '—'} />
                    <Symptom label="启动方式" value={claude.launch_label || claude.launch || '—'} />
                    <Symptom label="Git Bash" value={claude.git_bash || '不需要 / 未找到'} />
                    <Symptom label="模型" value={claude.model_display || '默认（CLI）'} />
                    <Symptom
                      label="能力"
                      value={
                        <span className="inline-flex flex-wrap gap-1">
                          <CapabilityChip label="print" enabled={!!claude.capabilities?.print} />
                          <CapabilityChip label="stream-json" enabled={!!claude.capabilities?.stream_json} />
                          <CapabilityChip label="permission-mode" enabled={!!claude.capabilities?.permission_mode} />
                          <CapabilityChip label="resume" enabled={!!claude.capabilities?.resume} />
                        </span>
                      }
                    />
                  </dl>
                )}

                {claude?.warnings?.length ? (
                  <ul className="mt-2 list-disc pl-4 text-[11.5px] leading-5 text-warning">
                    {claude.warnings.map((warning, index) => (
                      <li key={index}>{warning}</li>
                    ))}
                  </ul>
                ) : null}

                {(claude?.remediation || claude?.hint) && (
                  <div className="mt-2 rounded-lg bg-surface/70 px-2.5 py-2 text-[11.5px] leading-5 text-ink-2">
                    <span className="font-medium text-ink">建议：</span>
                    {claude.remediation || claude.hint}
                  </div>
                )}

                {claude?.attempts?.length ? (
                  <details className="mt-2 text-[11px] text-ink-3">
                    <summary className="cursor-pointer select-none">查看全部候选探测记录（{claude.attempts.length}）</summary>
                    <ul className="mt-1 space-y-0.5 break-all">
                      {claude.attempts.map((attempt, index) => (
                        <li key={index}>{attempt}</li>
                      ))}
                    </ul>
                  </details>
                ) : null}
              </div>
            </div>
          </div>

          {/* 其他依赖 */}
          {genericItems.map(({ key, title, item }) => (
            <div
              key={key}
              className={`rounded-xl border p-4 ${
                item?.ok ? 'border-success/25 bg-success-soft/30' : 'border-danger/25 bg-danger-soft/30'
              }`}
            >
              <div className="flex items-start gap-3">
                <span className={item?.ok ? 'mt-0.5 text-success' : 'mt-0.5 text-danger'}>
                  {item?.ok ? <CheckCircle2 size={17} /> : <XCircle size={17} />}
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2">
                    <span className="text-[13.5px] font-medium text-ink">{title}</span>
                    <span className={`badge ${item?.ok ? 'badge-success' : 'badge-danger'}`}>
                      {item?.ok ? '正常' : '异常'}
                    </span>
                  </div>
                  <div className="mt-1 break-all text-[12px] leading-5 text-ink-2">{item?.detail}</div>
                  {item?.hint && <div className="mt-1 text-[11px] text-ink-3">{item.hint}</div>}
                </div>
              </div>
            </div>
          ))}
        </div>
      ) : (
        <div className="rounded-xl border border-line bg-surface p-6 text-center text-[12.5px] text-ink-3">
          检查失败，请稍后重试
        </div>
      )}
    </div>
  );
}
