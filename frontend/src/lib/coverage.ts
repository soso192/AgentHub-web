/**
 * 覆盖率统一成 0..1。
 *
 * 不同模型/历史记录里可能是 `0.95`、`95`、`100`、`"95%"`；直接乘 100 会得到
 * 9500%/10000%。无法解析时返回 null。
 */
export function normalizeCoverage(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null;
  const raw =
    typeof value === 'number' ? value : Number(String(value).trim().replace(/%$/, ''));
  if (!Number.isFinite(raw)) return null;
  const ratio = raw > 1 ? raw / 100 : raw;
  return Math.min(1, Math.max(0, ratio));
}
