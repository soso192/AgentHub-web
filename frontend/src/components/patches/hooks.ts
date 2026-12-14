import { useCallback, useEffect, useState } from 'react';
import { patchApi } from '../../lib/patch';
import type { Product, ProjectEnv, WorkDirectory } from '../../lib/types';

export function useProducts(includeDeleted = false) {
  const [products, setProducts] = useState<Product[]>([]);
  const [loading, setLoading] = useState(false);
  const load = useCallback(async () => {
    setLoading(true);
    try {
      setProducts(await patchApi.products(includeDeleted));
    } catch {
      setProducts([]);
    } finally {
      setLoading(false);
    }
  }, [includeDeleted]);
  useEffect(() => {
    void load();
  }, [load]);
  return { products, loading, reload: load };
}

let projectEnvCache: ProjectEnv[] | null = null;
let projectEnvCacheAt = 0;
let projectEnvInflight: Promise<ProjectEnv[]> | null = null;
const PROJECT_ENV_CACHE_TTL = 30_000;

async function fetchProjectEnvsWithRetry(): Promise<ProjectEnv[]> {
  let lastError: unknown;
  for (let attempt = 0; attempt < 3; attempt += 1) {
    try {
      const list = await patchApi.projectEnvs();
      return Array.isArray(list) ? list : [];
    } catch (error) {
      lastError = error;
      if (attempt < 2) {
        await new Promise((resolve) => window.setTimeout(resolve, 300 * (attempt + 1)));
      }
    }
  }
  throw lastError instanceof Error ? lastError : new Error('项目环境加载失败');
}

function loadProjectEnvs(force: boolean): Promise<ProjectEnv[]> {
  if (
    !force &&
    projectEnvCache &&
    Date.now() - projectEnvCacheAt < PROJECT_ENV_CACHE_TTL
  ) {
    return Promise.resolve(projectEnvCache);
  }
  if (projectEnvInflight) return projectEnvInflight;
  projectEnvInflight = fetchProjectEnvsWithRetry()
    .then((list) => {
      projectEnvCache = list;
      projectEnvCacheAt = Date.now();
      return list;
    })
    .finally(() => {
      projectEnvInflight = null;
    });
  return projectEnvInflight;
}

export function useProjectEnvs() {
  const [envs, setEnvs] = useState<ProjectEnv[]>(projectEnvCache ?? []);
  // 初始就是 loading：避免首次打开弹窗时把“还没加载完”误判成“没有项目环境”。
  const [loading, setLoading] = useState(projectEnvCache === null);
  const [loaded, setLoaded] = useState(projectEnvCache !== null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(async (force = true) => {
    setLoading(true);
    setError(null);
    try {
      const list = await loadProjectEnvs(force);
      setEnvs(list);
      setLoaded(true);
    } catch (err) {
      const message = err instanceof Error ? err.message : '项目环境加载失败';
      setError(message);
      // 失败时保留上一次成功结果，不能把已配置的环境清空。
      if (projectEnvCache) {
        setEnvs(projectEnvCache);
        setLoaded(true);
      }
    } finally {
      setLoading(false);
    }
  }, []);
  useEffect(() => {
    void load(projectEnvCache === null);
  }, [load]);
  const reload = useCallback(() => load(true), [load]);
  return { envs, loading, loaded, error, reload };
}

export function useDirectories() {
  const [directories, setDirectories] = useState<WorkDirectory[]>([]);
  const [loading, setLoading] = useState(false);
  const load = useCallback(async () => {
    setLoading(true);
    try {
      setDirectories(await patchApi.directories());
    } catch {
      setDirectories([]);
    } finally {
      setLoading(false);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);
  return { directories, loading, reload: load };
}
