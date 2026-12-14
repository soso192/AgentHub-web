import { useEffect, useState } from 'react';
import { Download } from 'lucide-react';
import { api } from '../../lib/api';
import { Button, Checkbox, Dialog } from '../ui';
import { useToast } from '../ui/toast';

export function SessionExportDialog({
  open,
  sessionId,
  sessionName,
  artifactDir,
  onClose,
}: {
  open: boolean;
  sessionId: string | null;
  sessionName: string;
  artifactDir?: string;
  onClose: () => void;
}) {
  const toast = useToast();
  const [includeTools, setIncludeTools] = useState(true);
  const [includeAttachments, setIncludeAttachments] = useState(false);
  const [includeArtifacts, setIncludeArtifacts] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!open) return;
    setIncludeTools(true);
    setIncludeAttachments(false);
    setIncludeArtifacts(false);
  }, [open]);

  const saveBlob = (blob: Blob) => {
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    const safeName = (sessionName || '会话').replace(/[\\/:*?"<>|]/g, '_').slice(0, 60);
    const date = new Date().toISOString().slice(0, 10).replace(/-/g, '');
    anchor.href = url;
    anchor.download = `${safeName}-${date}.ccwebsession.zip`;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(url);
  };

  const submit = async () => {
    if (!sessionId) return;
    if (includeArtifacts && !artifactDir) {
      toast.error('当前会话没有可用产物目录');
      return;
    }
    setBusy(true);
    try {
      const blob = await api.sessions.exportPackage(sessionId, {
        includeToolResults: includeTools,
        includeAttachments,
        includeArtifacts,
        artifactDir,
      });
      saveBlob(blob);
      toast.success('会话包已导出');
      onClose();
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '导出失败');
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="导出会话"
      description="导出为 .ccwebsession.zip，可通过微信、邮件或共享盘发给其他人导入。"
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>
            取消
          </Button>
          <Button variant="primary" loading={busy} icon={<Download size={14} />} onClick={() => void submit()}>
            导出
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <div className="rounded-lg border border-warning/30 bg-warning-soft/40 px-3 py-2 text-[11.5px] leading-5 text-ink-2">
          本次导出会包含完整内部提示词、环境信息和会话上下文，请仅发送给可信用户。
        </div>
        <div className="space-y-2 rounded-lg border border-line p-3">
          <Checkbox
            checked={includeTools}
            onChange={setIncludeTools}
            label="包含工具调用和工具结果"
          />
          <Checkbox checked={includeAttachments} onChange={setIncludeAttachments} label="包含图片/附件" />
          <Checkbox
            checked={includeArtifacts}
            onChange={setIncludeArtifacts}
            label={artifactDir ? '包含会话产物（仅当前产物目录）' : '包含会话产物（当前会话无产物目录）'}
            disabled={!artifactDir}
          />
          {artifactDir && (
            <div className="break-all rounded bg-surface-2 px-2 py-1 font-mono text-[10.5px] text-ink-3">
              {artifactDir}
            </div>
          )}
        </div>
      </div>
    </Dialog>
  );
}
