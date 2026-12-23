import { useEffect, useId, useMemo, useState } from 'react';
import { BookOpen, CheckCircle2, FileText } from 'lucide-react';
import { Markdown } from '../Markdown';
import { Button } from '../ui';
import { useToast } from '../ui/toast';
import { cn } from '../../lib/utils';
import { useChatStore } from '../../store/chat';

export interface YearEndFormSpec {
  title: string;
  description: string;
  productOptions: string[];
}

export interface SubmittedYearEndValues {
  product: string;
  enhanceCode: boolean;
}

interface YearEndSource {
  title: string;
  kind?: string;
  url?: string;
}

type RichItem =
  | { kind: 'form'; spec: YearEndFormSpec }
  | { kind: 'sources'; sources: YearEndSource[] };

const DEFAULT_TITLE = '补充年结信息';
const DEFAULT_DESC = '按你的产品版本，出对应的详细流程或检查清单';

function toOptions(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const result: string[] = [];
  for (const item of value) {
    if (typeof item === 'string' && item.trim()) result.push(item.trim());
    else if (item && typeof item === 'object') {
      const record = item as Record<string, unknown>;
      const text = record.name ?? record.title ?? record.label ?? record.value;
      if (typeof text === 'string' && text.trim()) result.push(text.trim());
    }
  }
  return Array.from(new Set(result));
}

function parseFormSpec(raw: string): YearEndFormSpec | null {
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== 'object') return null;
    return {
      title: typeof parsed.title === 'string' && parsed.title.trim() ? parsed.title.trim() : DEFAULT_TITLE,
      description:
        typeof parsed.description === 'string' && parsed.description.trim()
          ? parsed.description.trim()
          : DEFAULT_DESC,
      productOptions: toOptions(parsed.productOptions ?? parsed.products),
    };
  } catch {
    return null;
  }
}

function parseSources(raw: string): YearEndSource[] | null {
  try {
    const parsed = JSON.parse(raw) as unknown;
    const list = Array.isArray(parsed)
      ? parsed
      : parsed && typeof parsed === 'object' && Array.isArray((parsed as { sources?: unknown }).sources)
        ? ((parsed as { sources: unknown[] }).sources)
        : null;
    if (!list) return null;
    const result: YearEndSource[] = [];
    for (const item of list) {
      if (typeof item === 'string' && item.trim()) {
        result.push({ title: item.trim() });
        continue;
      }
      if (item && typeof item === 'object') {
        const record = item as Record<string, unknown>;
        const title = record.title ?? record.name ?? record.doc ?? record.document ?? record.path;
        if (typeof title !== 'string' || !title.trim()) continue;
        const kind = record.kind ?? record.type ?? record.category;
        const url = record.url ?? record.link;
        result.push({
          title: title.trim(),
          kind: typeof kind === 'string' && kind.trim() ? kind.trim() : undefined,
          url: typeof url === 'string' && url.trim() ? url.trim() : undefined,
        });
      }
    }
    return result;
  } catch {
    return null;
  }
}

function parseRichText(text: string, streaming: boolean): { markdown: string; items: RichItem[] } {
  const pattern = /```[ \t]*year-end-(form|sources)[^\r\n]*\r?\n([\s\S]*?)```|<year-end-(form|sources)>([\s\S]*?)<\/year-end-\3>/gi;
  const matches: Array<{ start: number; end: number; kind: 'form' | 'sources'; body: string }> = [];
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    const kind = (match[1] || match[3] || '').toLowerCase();
    const body = match[2] ?? match[4] ?? '';
    if (kind === 'form' || kind === 'sources') {
      matches.push({ start: match.index, end: match.index + match[0].length, kind, body });
    }
  }

  let cursor = 0;
  let markdown = '';
  const items: RichItem[] = [];
  for (const item of matches) {
    const before = text.slice(cursor, item.start);
    if (item.kind === 'form') {
      const spec = parseFormSpec(item.body);
      if (!spec) continue;
      markdown += before;
      items.push({ kind: 'form', spec });
      cursor = item.end;
    } else {
      const sources = parseSources(item.body);
      if (!sources) continue;
      markdown += before;
      items.push({ kind: 'sources', sources });
      cursor = item.end;
    }
  }
  markdown += text.slice(cursor);

  if (streaming) {
    // 流式输出时，尚未闭合的标记不要以原始代码块闪出来。
    const candidates = ['```year-end-', '<year-end-'].map((needle) => markdown.indexOf(needle));
    const open = Math.min(...candidates.filter((index) => index >= 0));
    if (Number.isFinite(open)) markdown = markdown.slice(0, open);
  }
  return { markdown: markdown.trim(), items };
}

export function parseYearEndFormReply(text: string): SubmittedYearEndValues | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith('【表单回复】补充年结信息')) return null;
  const read = (label: string) => {
    const matched = trimmed.match(new RegExp(`^${label}：(.*)$`, 'm'));
    return matched ? matched[1].trim() : '';
  };
  const product = read('产品版本') || read('产品与版本');
  if (!product) return null;
  const flag = read('是否启用代码逻辑加强分析') || read('启用代码逻辑加强分析');
  const enhanceCode = /^(是|启用|开启|true|1|yes)$/i.test(flag);
  return { product, enhanceCode };
}

function RequiredMark() {
  return <span className="text-danger">*</span>;
}

export function YearEndInfoForm({
  spec,
  sessionId,
  submittedValues,
  onSubmitted,
}: {
  spec?: Partial<YearEndFormSpec>;
  sessionId?: string;
  submittedValues?: SubmittedYearEndValues | null;
  onSubmitted?: () => void;
}) {
  const toast = useToast();
  const sendMessage = useChatStore((state) => state.sendMessage);
  const groupName = useId();
  const title = spec?.title || DEFAULT_TITLE;
  const description = spec?.description || DEFAULT_DESC;
  const productOptions = spec?.productOptions || [];
  const [values, setValues] = useState<SubmittedYearEndValues>({
    product: '',
    enhanceCode: false,
  });
  const [localSubmitted, setLocalSubmitted] = useState<SubmittedYearEndValues | null>(null);
  const [sending, setSending] = useState(false);

  useEffect(() => {
    if (submittedValues) setValues(submittedValues);
  }, [submittedValues]);

  const submitted = submittedValues || localSubmitted;
  const shown = submitted || values;

  const submit = async () => {
    if (!sessionId) {
      toast.error('会话尚未准备好，请稍后再试');
      return;
    }
    if (!values.product.trim()) {
      toast.error('请填写产品版本');
      return;
    }
    const payload: SubmittedYearEndValues = {
      product: values.product.trim(),
      enhanceCode: values.enhanceCode,
    };
    const message = [
      '【表单回复】补充年结信息',
      `产品版本：${payload.product}`,
      `是否启用代码逻辑加强分析：${payload.enhanceCode ? '是' : '否'}`,
    ].join('\n');
    setSending(true);
    try {
      await sendMessage(message, sessionId);
      setLocalSubmitted(payload);
      onSubmitted?.();
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '提交年结信息失败');
    } finally {
      setSending(false);
    }
  };

  const inputClass =
    'h-9 w-full rounded-lg border border-line bg-surface-2 px-3 text-[12.5px] text-ink outline-none placeholder:text-ink-3 focus:border-accent/50 disabled:opacity-65';

  return (
    <div className="my-3 rounded-2xl border border-line bg-surface p-4 shadow-sm sm:p-5">
      <div className="flex items-start justify-between gap-3">
        <div>
          <div className="text-[14px] font-semibold text-ink">{title}</div>
          <div className="mt-0.5 text-[11.5px] text-ink-3">{description}</div>
        </div>
        {submitted && (
          <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-success-soft px-2 py-0.5 text-[11px] text-success">
            <CheckCircle2 size={12} />
            已提交
          </span>
        )}
      </div>
      <div className="my-3 border-t border-dashed border-line" />

      <label className="block">
        <span className="mb-1 flex items-center gap-1 text-[12px] font-medium text-ink-2">
          <RequiredMark /> 产品版本
        </span>
        <input
          type="text"
          list={productOptions.length ? `${groupName}-products` : undefined}
          value={shown.product}
          disabled={Boolean(submitted)}
          onChange={(event) =>
            setValues((current) => ({ ...current, product: event.target.value }))
          }
          placeholder={productOptions.length ? '请选择或输入产品版本' : '例如：NCC2005 / NC Cloud'}
          className={inputClass}
        />
        {productOptions.length > 0 && (
          <datalist id={`${groupName}-products`}>
            {productOptions.map((option) => (
              <option key={option} value={option} />
            ))}
          </datalist>
        )}
      </label>

      <label className="mt-4 flex cursor-pointer items-start gap-2.5 rounded-xl border border-line bg-surface-2/60 px-3 py-2.5">
        <input
          type="checkbox"
          checked={shown.enhanceCode}
          disabled={Boolean(submitted)}
          onChange={(event) =>
            setValues((current) => ({ ...current, enhanceCode: event.target.checked }))
          }
          className="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]"
        />
        <span className="min-w-0">
          <span className="block text-[12.5px] font-medium text-ink">
            是否启用代码逻辑加强分析
          </span>
          <span className="mt-0.5 block text-[11px] leading-4 text-ink-3">
            勾选后通过 patch_source MCP 检索产品源码，结合代码逻辑深入分析，耗时会更长
          </span>
        </span>
      </label>

      {!submitted && (
        <Button
          variant="primary"
          className="mt-4 w-full"
          loading={sending}
          onClick={() => void submit()}
        >
          提交
        </Button>
      )}
    </div>
  );
}

function YearEndSources({ sources }: { sources: YearEndSource[] }) {
  if (!sources.length) return null;
  return (
    <div className="mt-3">
      <div className="mb-1.5 flex items-center gap-1 text-[11px] text-ink-3">
        <BookOpen size={12} />
        知识库引用
      </div>
      <div className="flex flex-wrap gap-1.5">
        {sources.map((source, index) => {
          const label = source.kind ? `${source.kind}：${source.title}` : source.title;
          const className =
            'inline-flex max-w-[320px] items-center gap-1.5 rounded-lg border border-line bg-surface-2 px-2 py-1 text-[11px] text-ink-2';
          return source.url ? (
            <a
              key={`${source.title}-${index}`}
              href={source.url}
              target="_blank"
              rel="noopener noreferrer"
              title={label}
              className={cn(className, 'hover:border-accent/40 hover:text-accent')}
            >
              <FileText size={11} className="shrink-0 text-ink-3" />
              <span className="truncate">{label}</span>
            </a>
          ) : (
            <span key={`${source.title}-${index}`} title={label} className={className}>
              <FileText size={11} className="shrink-0 text-ink-3" />
              <span className="truncate">{label}</span>
            </span>
          );
        })}
      </div>
    </div>
  );
}

export function YearEndRichText({
  text,
  streaming = false,
  sessionId,
  submittedValues,
}: {
  text: string;
  streaming?: boolean;
  sessionId?: string;
  submittedValues?: SubmittedYearEndValues | null;
}) {
  const parsed = useMemo(() => parseRichText(text, streaming), [text, streaming]);
  return (
    <>
      {parsed.markdown && <Markdown text={parsed.markdown} streaming={streaming} />}
      {parsed.items.map((item, index) =>
        item.kind === 'form' ? (
          <YearEndInfoForm
            key={`year-end-form-${index}`}
            spec={item.spec}
            sessionId={sessionId}
            submittedValues={submittedValues}
          />
        ) : (
          <YearEndSources key={`year-end-sources-${index}`} sources={item.sources} />
        )
      )}
    </>
  );
}
