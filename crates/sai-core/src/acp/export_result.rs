//! 【共享服务】【导出结果】跨进程只传递导出路径或错误文本，保留原来的本地 I/O 接口。
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{io, path::PathBuf};

/// 【共享服务】【编码结果】将 value 中的错误转为文本交给 serializer，返回编码结果。
pub fn serialize<S: Serializer>(
    value: &io::Result<Option<PathBuf>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value
        .as_ref()
        .map_err(ToString::to_string)
        .serialize(serializer)
}

/// 【共享服务】【解码结果】从 deserializer 还原导出路径或可展示的 I/O 错误，返回解码结果。
pub fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<io::Result<Option<PathBuf>>, D::Error> {
    Ok(Result::<Option<PathBuf>, String>::deserialize(deserializer)?.map_err(io::Error::other))
}
