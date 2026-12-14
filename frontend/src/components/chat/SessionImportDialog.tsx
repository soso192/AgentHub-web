import { useEffect, useRef, useState } from 'react';
import { FolderOpen, Upload } from 'lucide-react';
import { api } from '../../lib/api';
import { Button, Dialog, Input, Select } from '../ui';
import { useToast } from '../ui/toast';

export function SessionImportDialog({
  open,
  onClose,
  onImported,
}: {
  open: boolean;
  onClose: () => void;
  onImported: (sessionId: string) => void;
}) {
  const toast = useToast();
  const fileRef = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [cwd, setCwd] = useState('');
  const [assistant, setAssistant] = useState('claude');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!open) return;
    setFile(null);
    setCwd('');
    setAssistant('claude');
    if (fileRef.current) fileRef.current.value = '';
  }, [open]);

  const pickFolder = async () => {
    try {
      const result = await api.pickFolder(cwd || undefined);
      if (result.success && result.path) setCwd(result.path);
      else if (result.error) toast.error(result.error);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '选择目录失败');
    }
  };

  const submit = async () => {
    if (!file) {
      toast.error('请选择 .ccwebsession.zip 会话包');
      return;
    }
    if (!cwd.trim()) {
      toast.error('请填写本机工作目录');
      return;
    }
    setBusy(true);
    try {
      const result = await api.sessions.importPackage(file, cwd.trim(), assistant);
      if (!result.success || !result.sessionId) {
        throw new Error(result.error || '导入失败');
      }
      toast.success('会话已导入');
      onImported(result.sessionId);
      onClose();
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '导入失败');
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="导入会话"
      description="选择 .ccwebsession.zip，并指定本机工作目录。导入会创建新会话，不覆盖原会话。"
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>
            取消
          </Button>
          <Button variant="primary" loading={busy} icon={<Upload size={14} />} onClick={() => void submit()}>
            导入
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <label className="block space-y-1 text-[12px] text-ink-2">
          <span>会话包</span>
          <input
            ref={fileRef}
            type="file"
            accept=".zip,.ccwebsession.zip,application/zip"
            className="input"
            onChange={(event) => setFile(event.target.files?.[0] || null)}
          />
        </label>
        <label className="block space-y-1 text-[12px] text-ink-2">
          <span>本机工作目录 <span className="text-danger">*</span></span>
          <div className="flex gap-2">
            <Input
              value={cwd}
              onChange={(event) => setCwd(event.target.value)}
              placeholder="例如 D:/projects/demo"
            />
            <Button size="sm" icon={<FolderOpen size={13} />} onClick={() => void pickFolder()}>
              选择
            </Button>
          </div>
        </label>
        <label className="block space-y-1 text-[12px] text-ink-2">
          <span>助手</span>
          <Select
            value={assistant}
            onChange={(event) => setAssistant(event.target.value)}
            options={[
              { value: 'claude', label: 'Claude Code' },
              { value: 'pi', label: 'Pi Agent' },
              { value: 'codex', label: 'Codex' },
            ]}
          />
        </label>
        <div className="text-[11.5px] leading-5 text-ink-3">
          导入后会话的 agent_session_id 为空，首次继续对话会使用历史上下文；产物会解压到当前工作目录的
          artifacts/ 下。
        </div>
      </div>
    </Dialog>
  );
}
