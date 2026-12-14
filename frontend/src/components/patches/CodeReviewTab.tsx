import { useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import {
  ChevronDown,
  Download,
  Eye,
  FileSpreadsheet,
  MessageSquare,
  Plus,
  RefreshCw,
  Square,
  Trash2,
} from 'lucide-react';
import { api } from '../../lib/api';
import type { CodeReviewCommit, CodeReviewRun, ProjectEnv } from '../../lib/types';
import { relativeTime, truncate } from '../../lib/utils';
import { useCodeReviewStore } from '../../store/codeReview';
import { Button, Checkbox, ConfirmDialog, Dialog, Input, Select } from '../ui';
import { useToast } from '../ui/toast';
import { useProjectEnvs } from './hooks';

const TARGET_OPTIONS = [
  // 工作区
  { value: 'workspace', label: '工作区改动', group: '工作区', hint: '审查当前工作区所有未提交改动：未暂存 + 已暂存 + 未跟踪文件。' },
  { value: 'unstaged', label: '未暂存改动', group: '工作区', hint: '只审查工作区里还没 git add 的修改。' },
  { value: 'staged', label: '已暂存改动', group: '工作区', hint: '只审查已经 git add、准备提交的修改。' },
  { value: 'untracked', label: '未跟踪文件', group: '工作区', hint: '只审查还没被 git 跟踪的新文件。' },
  // 时间
  { value: 'recent', label: '最近 N 天', group: '按时间', hint: '按天数拉取最近提交涉及的改动，可选是否包含未提交内容。' },
  { value: 'time_range', label: '时间范围', group: '按时间', hint: '按起止时间筛选这段时间内提交涉及的改动。' },
  { value: 'since_last_review', label: '自上次审查之后', group: '按时间', hint: '从该工程上一次已完成审查的时间点之后开始，只审新增改动。' },
  // 提交 / 分支
  { value: 'commit', label: '单次提交', group: '按提交', hint: '审查一个指定提交的全部改动。' },
  { value: 'commits', label: '多提交勾选', group: '按提交', hint: '从提交列表勾选多个（可不连续）提交，一起汇总审查。' },
  { value: 'range', label: '提交范围', group: '按提交', hint: '审查两个引用（分支/tag/哈希）之间的提交范围。' },
  { value: 'branch', label: '分支对比', group: '按提交', hint: '以当前 HEAD 相对基线分支 merge-base 的改动为审查范围。' },
  { value: 'since_tag', label: '自 tag 之后', group: '按提交', hint: '审查某个 tag 到 HEAD 之间的改动，适合版本发布后复盘。' },
  { value: 'compare', label: '对比两次审查', group: '按提交', hint: '选择两次历史审查，对比它们结束点之间的代码改动。' },
  // 条件
  { value: 'author', label: '按作者', group: '按条件', hint: '按提交作者筛选，可叠加时间范围。' },
  { value: 'requirement', label: '按需求号/关键字', group: '按条件', hint: '按提交信息里的需求号、JIRA 号或关键字筛选。' },
  // 文件
  { value: 'files', label: '指定文件/通配符', group: '按文件', hint: '手动填写路径或通配符（*、**、?），只审这些文件。' },
  { value: 'directory_time', label: '目录 + 时间过滤', group: '按文件', hint: '只审某个子目录下、某个时间范围内改过的文件。' },
  { value: 'directory', label: '目录', group: '按文件', hint: '对整个目录做全量审查，没有现成 diff，适合首次摸底。' },
  { value: 'patch', label: '补丁包（解压目录）', group: '按文件', hint: '审查解压后的补丁目录，适合上线前检查补丁内容。' },
  // 外部
  { value: 'pr', label: 'PR / MR 链接', group: '外部', hint: '读取 GitHub PR 或 GitLab MR 的 diff 后审查，需要本机 gh/glab 已登录。' },
];

const TARGET_GROUPS = ['工作区', '按时间', '按提交', '按条件', '按文件', '外部'];

function TargetPicker({
  value,
  onChange,
}: {
  value: string;
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const selected = TARGET_OPTIONS.find((item) => item.value === value) || TARGET_OPTIONS[0];

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (!ref.current?.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        onClick={() => setOpen((current) => !current)}
        className="input flex w-full items-center justify-between gap-2 text-left"
        aria-expanded={open}
      >
        <span className="truncate">{selected.label}</span>
        <ChevronDown size={14} className="shrink-0 text-ink-3" />
      </button>
      <div className="mt-1 flex items-start gap-1 text-[10.5px] leading-4 text-ink-3">
        <span className="mt-[1px] inline-flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-full border border-line text-[9px] font-semibold">
          ?
        </span>
        <span>{selected.hint}</span>
      </div>
      {open && (
        <div className="absolute left-0 top-full z-50 mt-1 max-h-[320px] w-[360px] overflow-auto rounded-xl border border-line bg-surface-2 p-1.5 shadow-pop">
          {TARGET_GROUPS.map((group) => {
            const items = TARGET_OPTIONS.filter((item) => item.group === group);
            if (!items.length) return null;
            return (
              <div key={group} className="mb-1">
                <div className="px-2 py-1 text-[10px] font-medium text-ink-3">{group}</div>
                {items.map((item) => (
                  <button
                    key={item.value}
                    type="button"
                    onClick={() => {
                      onChange(item.value);
                      setOpen(false);
                    }}
                    className={`flex w-full items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${
                      item.value === value ? 'bg-accent-soft text-accent' : 'text-ink-2 hover:bg-surface-3'
                    }`}
                  >
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center gap-1.5 text-[12px] font-medium">
                        {item.label}
                        <span
                          title={item.hint}
                          className="inline-flex h-3.5 w-3.5 shrink-0 cursor-help items-center justify-center rounded-full border border-line text-[9px] font-semibold text-ink-3"
                        >
                          ?
                        </span>
                      </span>
                      <span className="mt-0.5 block text-[10.5px] leading-4 text-ink-3">
                        {item.hint}
                      </span>
                    </span>
                  </button>
                ))}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

const STATUS_LABEL: Record<string, { label: string; tone: string }> = {
  running: { label: '审查中', tone: 'badge-warning' },
  completed: { label: '已完成', tone: 'badge-success' },
  partial: { label: '部分完成', tone: 'badge-accent' },
  failed: { label: '失败', tone: 'badge-danger' },
  cancelled: { label: '已取消', tone: 'badge-muted' },
};

function statusInfo(run: CodeReviewRun) {
  return STATUS_LABEL[run.status] || { label: run.status, tone: 'badge-muted' };
}

function countOf(run: CodeReviewRun, key: string): number {
  return Number(run.summary?.counts?.[key] || 0);
}

function totalComments(run: CodeReviewRun): number {
  if (run.comments?.length) return run.comments.length;
  return ['critical', 'high', 'medium', 'low'].reduce((sum, key) => sum + countOf(run, key), 0);
}

function RangePickCard({
  title,
  hint,
  value,
  commits,
  placeholder,
  inputPlaceholder,
  loadingCommits,
  onLoadCommits,
  onChange,
}: {
  title: string;
  hint: string;
  value: string;
  commits: CodeReviewCommit[];
  placeholder: string;
  inputPlaceholder: string;
  loadingCommits: boolean;
  onLoadCommits: () => void;
  onChange: (value: string) => void;
}) {
  const trimmed = value.trim();
  const options = commits.map((commit) => ({
    value: commit.hash,
    label: `${commit.short || commit.hash.slice(0, 8)} ${commit.subject || ''}`,
  }));
  // 手动输入的值（分支/标签/短哈希）作为「手动引用」选项显示，保证原生下拉框有对应项。
  if (trimmed && !commits.some((commit) => commit.hash === trimmed)) {
    options.unshift({ value: trimmed, label: `手动引用：${trimmed}` });
  }

  return (
    <div className="space-y-1.5 rounded-lg border border-line bg-surface p-2.5">
      <div className="flex items-baseline gap-2">
        <span className="text-[12px] font-medium text-ink-2">{title}</span>
        <span className="text-[11px] text-ink-3">{hint}</span>
      </div>
      {commits.length ? (
        <Select
          value={trimmed}
          onChange={(event) => onChange(event.target.value)}
          options={options}
          placeholder={placeholder}
        />
      ) : (
        // 没有提交列表时不渲染禁用下拉（点了没反应），改成明确的“读取提交”按钮。
        <Button size="sm" loading={loadingCommits} onClick={onLoadCommits} className="w-full">
          读取最近 100 条提交
        </Button>
      )}
      <Input
        value={value}
        onChange={(event) => onChange(event.target.value)}
        placeholder={inputPlaceholder}
      />
    </div>
  );
}

export function CodeReviewTab() {
  const navigate = useNavigate();
  const toast = useToast();
  const runs = useCodeReviewStore((state) => state.runs);
  const loading = useCodeReviewStore((state) => state.loading);
  const streaming = useCodeReviewStore((state) => state.streaming);
  const load = useCodeReviewStore((state) => state.load);
  const create = useCodeReviewStore((state) => state.create);
  const cancel = useCodeReviewStore((state) => state.cancel);
  const remove = useCodeReviewStore((state) => state.remove);
  const { envs } = useProjectEnvs();

  const [open, setOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<CodeReviewRun | null>(null);
  const [commits, setCommits] = useState<CodeReviewCommit[]>([]);
  const [loadingCommits, setLoadingCommits] = useState(false);
  const [tags, setTags] = useState<string[]>([]);
  const [loadingTags, setLoadingTags] = useState(false);
  const [preview, setPreview] = useState<{ count: number; files: string[]; truncated: boolean } | null>(null);
  const [form, setForm] = useState({
    envId: '',
    dir: '',
    targetType: 'workspace',
    commit: '',
    commitSelection: [] as string[],
    fromRef: '',
    toRef: '',
    author: '',
    requirement: '',
    sinceTag: '',
    compareFrom: '',
    compareTo: '',
    prUrl: '',
    since: '',
    until: '',
    recentDays: '7',
    branchBase: '',
    patterns: '',
    pathPrefix: '',
    extensions: '',
    changeFilter: '',
    preset: '',
    depth: 'standard',
    includeWorking: false,
    excludes: '',
    background: '',
  });

  useEffect(() => {
    void load();
  }, [load]);

  const selectedEnv: ProjectEnv | undefined = useMemo(
    () => envs.find((env) => String(env.id) === form.envId),
    [envs, form.envId]
  );

  useEffect(() => {
    if (!envs.length) return;
    setForm((current) => {
      if (current.envId) return current;
      const first = envs[0];
      return {
        ...current,
        envId: String(first.id || ''),
        dir: String(first.code_directory || current.dir || ''),
      };
    });
  }, [envs]);

  const chooseEnv = (envId: string) => {
    const env = envs.find((item) => String(item.id) === envId);
    setForm((current) => ({
      ...current,
      envId,
      dir: String(env?.code_directory || current.dir || ''),
    }));
  };

  const loadCommits = async () => {
    if (!form.dir.trim()) {
      toast.error('请先填写工程目录');
      return;
    }
    setLoadingCommits(true);
    try {
      const list = await api.codeReview.commits(form.dir.trim(), {
        author: form.author.trim() || undefined,
        keyword: form.requirement.trim() || undefined,
        since: form.since.trim() || undefined,
        until: form.until.trim() || undefined,
      });
      setCommits(list);
      if (!list.length) toast.info('该目录没有匹配的提交记录');
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '读取提交失败');
    } finally {
      setLoadingCommits(false);
    }
  };

  const loadTags = async () => {
    if (!form.dir.trim()) {
      toast.error('请先填写工程目录');
      return;
    }
    setLoadingTags(true);
    try {
      const list = await api.codeReview.tags(form.dir.trim());
      setTags(list);
      if (!list.length) toast.info('该目录没有 tag');
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '读取 tag 失败');
    } finally {
      setLoadingTags(false);
    }
  };

  const runHeadRef = (run: CodeReviewRun): string =>
    String(
      run.to_ref ||
        run.commit ||
        (run.commits?.length ? run.commits[run.commits.length - 1].hash : '') ||
        'HEAD'
    );

  const scopedKinds = [
    'workspace',
    'commits',
    'author',
    'requirement',
    'since_tag',
    'compare',
    'pr',
    'time_range',
    'recent',
    'staged',
    'unstaged',
    'untracked',
    'branch',
    'since_last_review',
    'files',
    'directory_time',
  ];

  const resolveScope = async () => {
    const dir = form.dir.trim();
    if (!dir) throw new Error('请先填写工程目录');
    const base = {
      dir,
      excludes: form.excludes.trim() || undefined,
      extensions: form.extensions.trim() || undefined,
      change_filter: form.changeFilter || undefined,
      preset: form.preset || undefined,
    };
    switch (form.targetType) {
      case 'commits':
        if (!form.commitSelection.length) throw new Error('请至少勾选一个提交');
        return api.codeReview.scope({ ...base, kind: 'commits', commits: form.commitSelection });
      case 'author':
        if (!form.author.trim()) throw new Error('请填写作者');
        return api.codeReview.scope({
          ...base,
          kind: 'author',
          author: form.author.trim(),
          since: form.since.trim() || undefined,
          until: form.until.trim() || undefined,
        });
      case 'requirement':
        if (!form.requirement.trim()) throw new Error('请填写需求号或关键字');
        return api.codeReview.scope({
          ...base,
          kind: 'requirement',
          requirement: form.requirement.trim(),
          author: form.author.trim() || undefined,
          since: form.since.trim() || undefined,
          until: form.until.trim() || undefined,
        });
      case 'since_tag':
        if (!form.sinceTag.trim()) throw new Error('请选择或填写起始 tag');
        return api.codeReview.scope({ ...base, kind: 'since_tag', since_tag: form.sinceTag.trim() });
      case 'compare': {
        const from = runs.find((item) => item.id === form.compareFrom);
        const to = runs.find((item) => item.id === form.compareTo);
        if (!from || !to) throw new Error('请选择两次审查记录');
        const fromRef = runHeadRef(from);
        const toRef = runHeadRef(to);
        if (fromRef === toRef) throw new Error('两次审查的结束点相同，无法对比');
        return api.codeReview.scope({
          ...base,
          kind: 'compare',
          from_ref: fromRef,
          to_ref: toRef,
        });
      }
      case 'pr':
        if (!form.prUrl.trim()) throw new Error('请填写 PR/MR 链接');
        return api.codeReview.scope({ ...base, kind: 'pr', pr_url: form.prUrl.trim() });
      case 'time_range':
        return api.codeReview.scope({
          ...base,
          kind: 'time_range',
          since: form.since.trim() || undefined,
          until: form.until.trim() || undefined,
          include_working: form.includeWorking,
        });
      case 'recent':
        return api.codeReview.scope({
          ...base,
          kind: 'recent',
          recent_days: Math.max(1, Number(form.recentDays) || 7),
          include_working: form.includeWorking,
        });
      case 'staged':
      case 'unstaged':
      case 'untracked':
      case 'workspace':
        return api.codeReview.scope({ ...base, kind: form.targetType });
      case 'branch':
        if (!form.branchBase.trim()) throw new Error('请填写基线分支，例如 main');
        return api.codeReview.scope({
          ...base,
          kind: 'branch',
          from_ref: form.branchBase.trim(),
        });
      case 'files':
        {
          const patterns = form.patterns
            .split(/[,\n]/)
            .map((item) => item.trim())
            .filter(Boolean);
          if (!patterns.length) throw new Error('请填写文件路径或通配符');
          return api.codeReview.scope({ ...base, kind: 'files', patterns });
        }
      case 'directory_time':
        return api.codeReview.scope({
          ...base,
          kind: 'directory_time',
          path_prefix: form.pathPrefix.trim(),
          since: form.since.trim() || undefined,
          until: form.until.trim() || undefined,
          include_working: form.includeWorking,
        });
      case 'since_last_review': {
        const candidates = runs
          .filter(
            (run) =>
              run.project_dir === dir &&
              !['running', 'creating'].includes(String(run.status)) &&
              (run.finished_at || run.created_at)
          )
          .sort((a, b) =>
            String(b.finished_at || b.created_at).localeCompare(
              String(a.finished_at || a.created_at)
            )
          );
        const latest = candidates[0];
        if (!latest) throw new Error('该工程还没有可用的历史审查记录');
        const since = latest.finished_at || latest.created_at;
        return api.codeReview.scope({
          ...base,
          kind: 'time_range',
          since,
          include_working: true,
        });
      }
      default:
        return null;
    }
  };

  const runPreview = async () => {
    if (!form.dir.trim()) {
      toast.error('请先填写工程目录');
      return;
    }
    try {
      if (scopedKinds.includes(form.targetType)) {
        const scope = await resolveScope();
        if (scope) {
          setPreview({ count: scope.files.length, files: scope.files.slice(0, 3), truncated: false });
          toast.success(`预计审查 ${scope.files.length} 个文件`);
        }
        return;
      }
      const result = await api.codeReview.preview({
        dir: form.dir.trim(),
        excludes: form.excludes,
      });
      setPreview(result);
      toast.success(`预计审查 ${result.count} 个文件${result.truncated ? '（已截断）' : ''}`);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '预览失败');
    }
  };

  const submit = async () => {
    if (!form.dir.trim()) {
      toast.error('请先填写工程目录');
      return;
    }
    if (form.targetType === 'commit' && !form.commit.trim()) {
      toast.error('请填写或选择提交');
      return;
    }
    if (form.targetType === 'range' && !form.fromRef.trim()) {
      toast.error('请填写起始引用');
      return;
    }
    if (form.targetType === 'commits' && !form.commitSelection.length) {
      toast.error('请至少勾选一个提交');
      return;
    }
    if (form.targetType === 'author' && !form.author.trim()) {
      toast.error('请填写作者');
      return;
    }
    if (form.targetType === 'requirement' && !form.requirement.trim()) {
      toast.error('请填写需求号或关键字');
      return;
    }
    if (form.targetType === 'since_tag' && !form.sinceTag.trim()) {
      toast.error('请选择或填写起始 tag');
      return;
    }
    if (form.targetType === 'compare' && (!form.compareFrom || !form.compareTo)) {
      toast.error('请选择两次审查记录');
      return;
    }
    if (form.targetType === 'pr' && !form.prUrl.trim()) {
      toast.error('请填写 PR/MR 链接');
      return;
    }
    if (form.targetType === 'branch' && !form.branchBase.trim()) {
      toast.error('请填写基线分支，例如 main');
      return;
    }
    if (form.targetType === 'files' && !form.patterns.trim()) {
      toast.error('请填写文件路径或通配符');
      return;
    }
    setSubmitting(true);
    try {
      const scope = scopedKinds.includes(form.targetType) ? await resolveScope() : null;
      const run = await create({
        dir: form.dir.trim(),
        targetType: form.targetType as CodeReviewRun['target_type'],
        commit: form.commit.trim() || undefined,
        commits:
          form.targetType === 'commit' && form.commit.trim()
            ? [form.commit.trim()]
            : form.targetType === 'commits'
              ? form.commitSelection
              : [],
        fromRef: scope?.base_ref || form.fromRef.trim() || undefined,
        toRef: scope?.head_ref || form.toRef.trim() || undefined,
        excludes: form.excludes.trim() || undefined,
        background: form.background.trim() || undefined,
        author: form.author.trim() || undefined,
        requirement: form.requirement.trim() || undefined,
        sinceTag: form.sinceTag.trim() || undefined,
        prUrl: form.prUrl.trim() || undefined,
        compareRunIds:
          form.targetType === 'compare'
            ? [form.compareFrom, form.compareTo].filter(Boolean)
            : undefined,
        scope: scope || undefined,
        depth: form.depth as 'quick' | 'standard' | 'deep',
        projectName: selectedEnv?.project_name,
        product: selectedEnv?.product_name,
        version: selectedEnv?.product_version,
      });
      setOpen(false);
      setPreview(null);
      setCommits([]);
      navigate(`/code_review.html?run_id=${encodeURIComponent(run.id)}`);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '创建审查失败');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <div className="text-[13px] text-ink-3">
          共 {runs.length} 次审查，审查过程会保存在聊天会话中
        </div>
        <div className="flex-1" />
        <Button size="sm" variant="ghost" icon={<RefreshCw size={13} />} onClick={() => void load()}>
          刷新
        </Button>
        <Button size="sm" variant="primary" icon={<Plus size={14} />} onClick={() => setOpen(true)}>
          新建审查
        </Button>
      </div>

      <div className="panel overflow-hidden">
        <table className="w-full text-[12px]">
          <thead className="bg-surface-2 text-left text-[11.5px] text-ink-3">
            <tr>
              <th className="px-3 py-2 font-medium">标题</th>
              <th className="px-3 py-2 font-medium">对象</th>
              <th className="px-3 py-2 font-medium">工程</th>
              <th className="px-3 py-2 font-medium">状态</th>
              <th className="px-3 py-2 font-medium">问题</th>
              <th className="px-3 py-2 font-medium">时间</th>
              <th className="px-3 py-2 text-right font-medium">操作</th>
            </tr>
          </thead>
          <tbody>
            {loading && !runs.length && (
              <tr>
                <td colSpan={7} className="px-3 py-8 text-center text-ink-3">
                  加载中…
                </td>
              </tr>
            )}
            {!loading && !runs.length && (
              <tr>
                <td colSpan={7} className="px-3 py-10 text-center text-ink-3">
                  还没有审查记录。点击右上角“新建审查”，选择目录或提交开始。
                </td>
              </tr>
            )}
            {runs.map((run) => {
              const info = statusInfo(run);
              const active = streaming[run.id] || run.status === 'running';
              return (
                <tr key={run.id} className="border-t border-line hover:bg-surface-2/60">
                  <td className="max-w-[280px] px-3 py-2">
                    <button
                      className="block max-w-full truncate text-left font-medium text-ink hover:text-accent"
                      title={run.title}
                      onClick={() => navigate(`/code_review.html?run_id=${encodeURIComponent(run.id)}`)}
                    >
                      {truncate(run.title, 42)}
                    </button>
                    {run.error && <div className="mt-0.5 truncate text-[11px] text-danger">{run.error}</div>}
                  </td>
                  <td className="px-3 py-2 text-ink-2">
                    {TARGET_OPTIONS.find((item) => item.value === run.target_type)?.label || run.target_type}
                  </td>
                  <td className="max-w-[180px] truncate px-3 py-2 text-ink-2" title={run.project_dir}>
                    {run.project_name || run.project_dir}
                  </td>
                  <td className="px-3 py-2">
                    <span className={`badge ${info.tone}`}>
                      {active && <span className="live-dot" />}
                      {info.label}
                    </span>
                  </td>
                  <td className="px-3 py-2 text-ink-2">
                    {totalComments(run)} 条
                    <span className="ml-1 text-[11px] text-ink-3">
                      严 {countOf(run, 'critical')} / 高 {countOf(run, 'high')}
                    </span>
                  </td>
                  <td className="px-3 py-2 text-ink-3">{relativeTime(run.created_at)}</td>
                  <td className="px-3 py-2">
                    <div className="flex items-center justify-end gap-1">
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={<Eye size={13} />}
                        onClick={() => navigate(`/code_review.html?run_id=${encodeURIComponent(run.id)}`)}
                      >
                        查看
                      </Button>
                      {run.session_id && (
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={<MessageSquare size={13} />}
                          onClick={() => navigate(`/chat.html?session=${encodeURIComponent(run.session_id!)}`)}
                        >
                          会话
                        </Button>
                      )}
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={<Download size={13} />}
                        onClick={() => window.open(api.codeReview.xlsxUrl(run.id), '_blank')}
                      >
                        Excel
                      </Button>
                      {active ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={<Square size={12} />}
                          onClick={() => void cancel(run.id)}
                        >
                          取消
                        </Button>
                      ) : (
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={<Trash2 size={13} />}
                          onClick={() => setDeleteTarget(run)}
                        >
                          删除
                        </Button>
                      )}
                    </div>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>

      <Dialog
        open={open}
        onClose={() => setOpen(false)}
        title="新建代码审查"
        description="审查会创建一个普通聊天会话，过程可在聊天页查看"
        width="max-w-2xl"
        footer={
          <>
            <Button onClick={() => setOpen(false)}>取消</Button>
            <Button variant="primary" loading={submitting} onClick={() => void submit()}>
              开始审查
            </Button>
          </>
        }
      >
        <div className="space-y-3">
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label className="space-y-1 text-[12px] text-ink-2">
              <span>项目环境</span>
              <Select
                value={form.envId}
                onChange={(event) => chooseEnv(event.target.value)}
                options={envs.map((env) => ({
                  value: String(env.id),
                  label: `${env.project_name} · ${env.product_name || ''} ${env.product_version || ''}`,
                }))}
                placeholder={envs.length ? undefined : '未配置项目环境'}
              />
            </label>
            <label className="space-y-1 text-[12px] text-ink-2">
              <span>审查对象</span>
              <TargetPicker
                value={form.targetType}
                onChange={(value) => setForm({ ...form, targetType: value })}
              />
            </label>
          </div>

          <label className="block space-y-1 text-[12px] text-ink-2">
            <span>工程目录</span>
            <div className="flex gap-2">
              <Input
                value={form.dir}
                onChange={(event) => setForm({ ...form, dir: event.target.value })}
                placeholder="例如 D:/work/fbip-customer"
              />
              <Button
                size="sm"
                icon={<FileSpreadsheet size={13} />}
                onClick={() => void runPreview()}
              >
                预览
              </Button>
            </div>
            {preview && (
              <div className="text-[11.5px] text-ink-3">
                预计 {preview.count} 个文件{preview.truncated ? '（已截断，建议缩小目录）' : ''}
                {preview.files.length ? `：${preview.files.slice(0, 3).join('、')}…` : ''}
              </div>
            )}
          </label>

          {(form.targetType === 'commits' ||
            form.targetType === 'author' ||
            form.targetType === 'requirement') && (
            <div className="space-y-2">
              {(form.targetType === 'author' || form.targetType === 'requirement') && (
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <Input
                    value={form.author}
                    onChange={(event) => setForm({ ...form, author: event.target.value })}
                    placeholder={form.targetType === 'author' ? '作者姓名/邮箱（必填）' : '作者过滤（可选）'}
                  />
                  <Input
                    value={form.requirement}
                    onChange={(event) => setForm({ ...form, requirement: event.target.value })}
                    placeholder={form.targetType === 'requirement' ? '需求号/提交信息关键字（必填）' : '提交信息关键字（可选）'}
                  />
                  <Input
                    value={form.since}
                    onChange={(event) => setForm({ ...form, since: event.target.value })}
                    placeholder="起始时间（可选），如 2026-12-01"
                  />
                  <Input
                    value={form.until}
                    onChange={(event) => setForm({ ...form, until: event.target.value })}
                    placeholder="结束时间（可选），如 2026-12-08"
                  />
                </div>
              )}
              <div className="flex items-center gap-2">
                <Button size="sm" loading={loadingCommits} onClick={() => void loadCommits()}>
                  读取匹配提交
                </Button>
                <span className="text-[11.5px] text-ink-3">
                  {form.targetType === 'commits' ? '勾选要一起审查的提交' : '用于确认过滤条件'}
                </span>
              </div>
              {commits.length > 0 && (
                <div className="max-h-48 overflow-auto rounded-lg border border-line">
                  {commits.map((commit) => {
                    const checked = form.commitSelection.includes(commit.hash);
                    return (
                      <div
                        key={commit.hash}
                        className="flex items-center gap-2 border-b border-line px-3 py-1.5 last:border-0 hover:bg-surface-2"
                      >
                        {form.targetType === 'commits' && (
                          <Checkbox
                            checked={checked}
                            onChange={(value) =>
                              setForm((current) => ({
                                ...current,
                                commitSelection: value
                                  ? [...current.commitSelection, commit.hash]
                                  : current.commitSelection.filter((hash) => hash !== commit.hash),
                              }))
                            }
                          />
                        )}
                        <div className="min-w-0 flex-1 truncate text-[11.5px] text-ink-2">
                          <span className="font-mono text-accent">
                            {commit.short || commit.hash.slice(0, 8)}
                          </span>
                          <span className="ml-2">{commit.subject}</span>
                          <span className="ml-2 text-ink-3">{commit.author}</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
              {form.targetType !== 'commits' && commits.length > 0 && (
                <div className="text-[11.5px] text-ink-3">
                  将审查匹配到的 {commits.length} 个提交；可在预览中确认最终文件数。
                </div>
              )}
            </div>
          )}

          {form.targetType === 'since_tag' && (
            <div className="space-y-2">
              <div className="flex items-center gap-2">
                <Button size="sm" loading={loadingTags} onClick={() => void loadTags()}>
                  读取 tag
                </Button>
                <span className="text-[11.5px] text-ink-3">选择基线，审查 tag 之后到 HEAD 的改动</span>
              </div>
              {tags.length > 0 && (
                <Select
                  value={tags.includes(form.sinceTag) ? form.sinceTag : ''}
                  onChange={(event) => setForm({ ...form, sinceTag: event.target.value })}
                  options={tags.map((tag) => ({ value: tag, label: tag }))}
                  placeholder="选择 tag"
                />
              )}
              <Input
                value={form.sinceTag}
                onChange={(event) => setForm({ ...form, sinceTag: event.target.value })}
                placeholder="也可以手动填 tag，如 v1.0.14"
              />
            </div>
          )}

          {form.targetType === 'compare' && (
            <div className="space-y-2">
              <div className="text-[11.5px] text-ink-3">
                选择同一个工程的两次历史审查，对比它们结束点之间的代码改动。
              </div>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <Select
                  value={form.compareFrom}
                  onChange={(event) => setForm({ ...form, compareFrom: event.target.value })}
                  options={runs
                    .filter((run) => run.project_dir === form.dir.trim())
                    .map((run) => ({
                      value: run.id,
                      label: `${run.title}（${run.status}）${runHeadRef(run).slice(0, 8)}`,
                    }))}
                  placeholder="较早的审查"
                />
                <Select
                  value={form.compareTo}
                  onChange={(event) => setForm({ ...form, compareTo: event.target.value })}
                  options={runs
                    .filter((run) => run.project_dir === form.dir.trim())
                    .map((run) => ({
                      value: run.id,
                      label: `${run.title}（${run.status}）${runHeadRef(run).slice(0, 8)}`,
                    }))}
                  placeholder="较新的审查"
                />
              </div>
            </div>
          )}

          {form.targetType === 'pr' && (
            <div className="space-y-2">
              <Input
                value={form.prUrl}
                onChange={(event) => setForm({ ...form, prUrl: event.target.value })}
                placeholder="PR/MR 链接，如 https://github.com/org/repo/pull/123"
              />
              <div className="text-[11.5px] text-ink-3">
                平台会优先用 `gh pr diff` 或 `glab mr diff` 读取 diff；需要本机已安装并登录对应 CLI。
              </div>
            </div>
          )}

          {(form.targetType === 'commit' || form.targetType === 'range') && (
            <div className="space-y-2">
              <div className="flex items-center gap-2">
                <Button size="sm" loading={loadingCommits} onClick={() => void loadCommits()}>
                  读取提交
                </Button>
                <span className="text-[11.5px] text-ink-3">最近 100 条提交</span>
              </div>
              {form.targetType === 'commit' && (
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <Input
                    value={form.commit}
                    onChange={(event) => setForm({ ...form, commit: event.target.value })}
                    placeholder="提交哈希或标签"
                  />
                  {commits.length > 0 && (
                    <Select
                      value=""
                      onChange={(event) => event.target.value && setForm({ ...form, commit: event.target.value })}
                      options={commits.map((commit) => ({
                        value: commit.hash,
                        label: `${commit.short || commit.hash.slice(0, 8)} ${commit.subject || ''}`,
                      }))}
                      placeholder="从提交列表选择"
                    />
                  )}
                </div>
              )}

              {form.targetType === 'range' && (
                <div className="space-y-2">
                  <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                    <RangePickCard
                      title="起始提交（不含）"
                      hint="较早"
                      value={form.fromRef}
                      commits={commits}
                      placeholder="从提交列表选择起点"
                      inputPlaceholder="或手动填分支/标签/短哈希，例如 main、HEAD~2"
                      loadingCommits={loadingCommits}
                      onLoadCommits={() => void loadCommits()}
                      onChange={(value) => setForm((current) => ({ ...current, fromRef: value }))}
                    />
                    <RangePickCard
                      title="结束提交（含）"
                      hint="较新，默认 HEAD"
                      value={form.toRef}
                      commits={commits}
                      placeholder="默认 HEAD，或选择终点"
                      inputPlaceholder="或手动填分支/标签/短哈希（留空=HEAD）"
                      loadingCommits={loadingCommits}
                      onLoadCommits={() => void loadCommits()}
                      onChange={(value) => setForm((current) => ({ ...current, toRef: value }))}
                    />
                  </div>
                  <div className="flex justify-end">
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() =>
                        setForm((current) => ({
                          ...current,
                          fromRef: current.toRef,
                          toRef: current.fromRef,
                        }))
                      }
                    >
                      交换起点/终点
                    </Button>
                  </div>
                  <div className="rounded-lg bg-surface-2/60 px-3 py-2 text-[11.5px] text-ink-3">
                    范围：
                    <span className="mx-1 font-mono text-ink-2">{form.fromRef.trim() || '…'}</span>
                    →
                    <span className="mx-1 font-mono text-ink-2">{form.toRef.trim() || 'HEAD'}</span>
                  </div>
                </div>
              )}

              {commits.length > 0 && (
                <div className="max-h-48 overflow-auto rounded-lg border border-line">
                  {commits.map((commit) => (
                    <div
                      key={commit.hash}
                      className="flex items-center gap-2 border-b border-line px-3 py-1.5 last:border-0 hover:bg-surface-2"
                    >
                      <div className="min-w-0 flex-1 truncate text-[11.5px] text-ink-2">
                        <span className="font-mono text-accent">{commit.short || commit.hash.slice(0, 8)}</span>
                        <span className="ml-2">{commit.subject}</span>
                        <span className="ml-2 text-ink-3">{commit.author}</span>
                      </div>
                      <div className="flex shrink-0 items-center gap-1">
                        {form.targetType === 'commit' ? (
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() => setForm((current) => ({ ...current, commit: commit.hash }))}
                          >
                            设为本次提交
                          </Button>
                        ) : (
                          <>
                            <Button
                              size="sm"
                              variant="ghost"
                              onClick={() => setForm((current) => ({ ...current, fromRef: commit.hash }))}
                            >
                              设为起点
                            </Button>
                            <Button
                              size="sm"
                              variant="ghost"
                              onClick={() => setForm((current) => ({ ...current, toRef: commit.hash }))}
                            >
                              设为终点
                            </Button>
                          </>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          {form.targetType === 'time_range' && (
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <Input
                value={form.since}
                onChange={(event) => setForm({ ...form, since: event.target.value })}
                placeholder="起始时间，如 2026-12-01 或 2026-12-01T09:00:00+08:00"
              />
              <Input
                value={form.until}
                onChange={(event) => setForm({ ...form, until: event.target.value })}
                placeholder="结束时间（留空=现在）"
              />
              <label className="flex items-center gap-2 text-[11.5px] text-ink-3">
                <Checkbox
                  checked={form.includeWorking}
                  onChange={(value) => setForm({ ...form, includeWorking: value })}
                  label="同时包含未提交的工作区改动"
                />
              </label>
            </div>
          )}

          {form.targetType === 'recent' && (
            <div className="flex flex-wrap items-center gap-3">
              <Select
                className="w-[140px]"
                value={form.recentDays}
                onChange={(event) => setForm({ ...form, recentDays: event.target.value })}
                options={[
                  { value: '1', label: '最近 1 天' },
                  { value: '3', label: '最近 3 天' },
                  { value: '7', label: '最近 7 天' },
                  { value: '30', label: '最近 30 天' },
                ]}
              />
              <Checkbox
                checked={form.includeWorking}
                onChange={(value) => setForm({ ...form, includeWorking: value })}
                label="同时包含未提交的工作区改动"
              />
            </div>
          )}

          {form.targetType === 'branch' && (
            <Input
              value={form.branchBase}
              onChange={(event) => setForm({ ...form, branchBase: event.target.value })}
              placeholder="基线分支，例如 main、develop、origin/release"
            />
          )}

          {form.targetType === 'files' && (
            <div className="space-y-1">
              <textarea
                className="input min-h-[64px] w-full resize-y font-mono text-[12px]"
                value={form.patterns}
                onChange={(event) => setForm({ ...form, patterns: event.target.value })}
                placeholder="每行/逗号一个路径或通配符，例如：&#10;src/**/*.java&#10;**/*.sql&#10;pom.xml"
              />
              <div className="text-[11px] text-ink-3">
                支持 `*`（不跨目录）、`**`（跨目录）、`?`；目录路径会自动匹配其下文件。
              </div>
            </div>
          )}

          {form.targetType === 'directory_time' && (
            <div className="space-y-2">
              <Input
                value={form.pathPrefix}
                onChange={(event) => setForm({ ...form, pathPrefix: event.target.value })}
                placeholder="子目录前缀，例如 src/main/java/com/example"
              />
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <Input
                  value={form.since}
                  onChange={(event) => setForm({ ...form, since: event.target.value })}
                  placeholder="起始时间"
                />
                <Input
                  value={form.until}
                  onChange={(event) => setForm({ ...form, until: event.target.value })}
                  placeholder="结束时间（留空=现在）"
                />
              </div>
              <Checkbox
                checked={form.includeWorking}
                onChange={(value) => setForm({ ...form, includeWorking: value })}
                label="同时包含未提交的工作区改动"
              />
            </div>
          )}

          {form.targetType === 'since_last_review' && (
            <div className="rounded-lg bg-surface-2 px-3 py-2 text-[11.5px] text-ink-3">
              自动取该工程最近一次已完成审查的结束时间，只审之后的提交和工作区改动。
            </div>
          )}

          {['staged', 'unstaged', 'untracked'].includes(form.targetType) && (
            <div className="rounded-lg bg-surface-2 px-3 py-2 text-[11.5px] text-ink-3">
              {form.targetType === 'staged'
                ? '只审查已 git add 的内容。'
                : form.targetType === 'unstaged'
                  ? '只审查工作区尚未 git add 的内容。'
                  : '只审查尚未被 git 跟踪的新文件。'}
            </div>
          )}

          {scopedKinds.includes(form.targetType) && form.targetType !== 'pr' && (
            <div className="grid grid-cols-1 gap-2 rounded-lg border border-line p-3 sm:grid-cols-2">
              <label className="space-y-1 text-[11.5px] text-ink-3">
                <span>预设筛选</span>
                <Select
                  value={form.preset}
                  onChange={(event) => setForm({ ...form, preset: event.target.value })}
                  options={[
                    { value: '', label: '不启用预设' },
                    { value: 'dependency', label: '依赖变更' },
                    { value: 'database', label: '数据库/SQL 变更' },
                    { value: 'config_deploy', label: '配置/部署变更' },
                    { value: 'security', label: '安全敏感改动' },
                    { value: 'risky', label: '高风险（依赖+DB+配置+安全）' },
                  ]}
                />
              </label>
              <label className="space-y-1 text-[11.5px] text-ink-3">
                <span>变更类型</span>
                <Select
                  value={form.changeFilter}
                  onChange={(event) => setForm({ ...form, changeFilter: event.target.value })}
                  options={[
                    { value: '', label: '全部变更' },
                    { value: 'A', label: '只看新增' },
                    { value: 'M', label: '只看修改' },
                    { value: 'D', label: '只看删除' },
                    { value: 'R', label: '只看重命名' },
                  ]}
                />
              </label>
              <label className="space-y-1 text-[11.5px] text-ink-3">
                <span>文件类型（可选，逗号分隔）</span>
                <Input
                  value={form.extensions}
                  onChange={(event) => setForm({ ...form, extensions: event.target.value })}
                  placeholder="例如 java,sql,xml"
                />
              </label>
              <label className="space-y-1 text-[11.5px] text-ink-3">
                <span>审查深度</span>
                <Select
                  value={form.depth}
                  onChange={(event) => setForm({ ...form, depth: event.target.value })}
                  options={[
                    { value: 'quick', label: '快速：只看改动行' },
                    { value: 'standard', label: '标准：改动+直接上下文' },
                    { value: 'deep', label: '深度：追调用方/数据流' },
                  ]}
                />
              </label>
            </div>
          )}

          <label className="block space-y-1 text-[12px] text-ink-2">
            <span>排除规则（可选，逗号分隔）</span>
            <Input
              value={form.excludes}
              onChange={(event) => setForm({ ...form, excludes: event.target.value })}
              placeholder="例如 **/generated/**,**/test/**"
            />
          </label>

          <label className="block space-y-1 text-[12px] text-ink-2">
            <span>业务背景（可选）</span>
            <textarea
              className="input min-h-[72px] w-full resize-y"
              value={form.background}
              onChange={(event) => setForm({ ...form, background: event.target.value })}
              placeholder="这次改动要解决什么问题，或需要重点关注的调用方"
            />
          </label>
        </div>
      </Dialog>

      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onClose={() => setDeleteTarget(null)}
        title="删除审查记录？"
        description="只删除本机审查记录，聊天会话和已导出的报告不受影响。"
        confirmText="删除"
        danger
        onConfirm={() => {
          if (deleteTarget) void remove(deleteTarget.id);
          setDeleteTarget(null);
        }}
      />
    </div>
  );
}
