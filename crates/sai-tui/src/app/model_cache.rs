//! 【模型选择】【本地缓存】隔离不同连接的模型目录，失败时保留上次成功结果。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::kernel::discovery::targets::ProviderTarget;
use crate::kernel::discovery::{DiscoveredModel, DiscoveredProviderResult, resolve_key_for_probe};

/// 【模型选择】【缓存标识】根据服务商连接和凭据生成摘要，返回不含明文密钥的文件名。
pub(super) fn cache_key(target: &ProviderTarget) -> String {
    let mut hash = Sha256::new();
    let headers: BTreeMap<_, _> = target.request.headers.iter().collect();
    for value in [
        &target.id,
        &target.base_url,
        target.api.as_str(),
        &target.key,
    ]
    .into_iter()
    .chain(
        headers
            .into_iter()
            .flat_map(|(k, v)| [k.as_str(), v.as_str()]),
    ) {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value);
    }
    format!("{:x}.json", hash.finalize())
}

/// 【模型选择】【读取缓存】从目录 dir 读取 key 对应的模型，缺失或损坏时返回空列表。
pub(super) fn read(dir: &Path, key: &str) -> Vec<DiscoveredModel> {
    std::fs::read(dir.join(key))
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

/// 【模型选择】【写入缓存】将非空模型列表原子写入 dir 下的 key，返回写入结果。
pub(super) fn write(dir: &Path, key: &str, models: &[DiscoveredModel]) -> std::io::Result<()> {
    if models.is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec(models)?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{:016x}.tmp", rand::random::<u64>()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = file.write_all(&bytes);
    drop(file);
    let result = result.and_then(|()| std::fs::rename(&tmp, dir.join(key)));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

/// 【模型选择】【接入标识】根据探测结果 found 和原始凭据 raw_key 返回向导对应的缓存文件名。
#[cfg(test)]
pub(super) fn connected_key(found: &DiscoveredProviderResult, raw_key: &str) -> String {
    request_key(found, raw_key, &Default::default())
}

/// 【模型选择】【请求隔离】按 found、raw_key 和运行时供应商配置 request 返回缓存文件名，不包含任何模型私有请求头。
pub(super) fn request_key(
    found: &DiscoveredProviderResult,
    raw_key: &str,
    request: &crate::kernel::ai::RequestConfig,
) -> String {
    cache_key(&ProviderTarget {
        id: found.provider_id.clone(),
        base_url: found.base_url.clone(),
        api: found.api,
        key: resolve_key_for_probe(raw_key),
        request: request.clone(),
    })
}
