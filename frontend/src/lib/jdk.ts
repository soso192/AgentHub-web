import { api } from './api';
import type { ProjectEnv } from './types';

export type JdkSource = 'project_env' | 'runtime' | 'JAVA_HOME' | 'home_jdk' | '';

export interface ResolvedJdk {
  path: string;
  source: JdkSource;
  version: string;
  candidates: Array<{ version: string; path: string }>;
  /** 没有唯一命中时给界面的提示，例如“需要确认 JDK 版本”。 */
  note?: string;
}

/**
 * JDK 解析优先级：项目环境 > 实施版 runtime 内置 JDK > 系统 JAVA_HOME > package_path 浅扫。
 *
 * runtime 有多个版本时按产品版本主版本号匹配 jdk8/jdk17/jdk21；
 * 未命中不静默选一个，返回 candidates + note 让界面提示确认。
 */
export async function resolveProjectJdk(env: ProjectEnv): Promise<ResolvedJdk> {
  const fromProject = String(env.local_jdk_path || '').trim();
  if (fromProject) {
    return { path: fromProject, source: 'project_env', version: '', candidates: [] };
  }

  const home = String(env.package_path || '').trim();
  if (!home) {
    return { path: '', source: '', version: '', candidates: [] };
  }

  try {
    const check = await api.envCheck(home);
    const candidates = check.runtime_jdk?.candidates || [];
    const major = String(env.product_version || '').trim().split('.')[0];
    const wanted = major ? `jdk${major}` : '';
    const chosen = wanted ? candidates.find((item) => item.version === wanted) : undefined;
    if (chosen) {
      return { path: chosen.path, source: 'runtime', version: chosen.version, candidates };
    }

    if (check.java?.ok && check.java.source === 'JAVA_HOME' && check.java.java_home) {
      return {
        path: String(check.java.java_home),
        source: 'JAVA_HOME',
        version: '',
        candidates,
      };
    }

    if (check.home_jdk?.ok && check.home_jdk.path) {
      return {
        path: String(check.home_jdk.path),
        source: 'home_jdk',
        version: '',
        candidates,
      };
    }

    return {
      path: '',
      source: '',
      version: '',
      candidates,
      note: candidates.length ? '内置 JDK 版本与产品版本未匹配，请确认 JDK 版本' : undefined,
    };
  } catch {
    return { path: '', source: '', version: '', candidates: [] };
  }
}

export function jdkSourceLabel(source: JdkSource | string): string {
  switch (source) {
    case 'project_env':
      return '项目环境';
    case 'runtime':
      return '实施版内置运行时';
    case 'JAVA_HOME':
      return '系统 JAVA_HOME';
    case 'home_jdk':
      return 'package_path 下自动发现';
    default:
      return '未登记';
  }
}
