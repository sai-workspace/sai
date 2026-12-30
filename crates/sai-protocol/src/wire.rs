//! 【共享服务】【本机传输】长度前缀限制内存使用，双向握手校验当前档案与进程代际。
use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Serialize, de::DeserializeOwned};
use sha2::Sha256;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: usize = 64 * 1024 * 1024;
pub const VERSION: u32 = 1;

/// 【共享服务】【写帧】将 value 编码为受限长度的单帧写入 stream，返回发送结果。
pub async fn write<W: AsyncWrite + Unpin, T: Serialize>(stream: &mut W, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_FRAME, "消息超过本机传输上限");
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

/// 【共享服务】【读帧】读取 stream 的一条完整消息，返回解码结果；调用方必须在取消读取后关闭连接。
pub async fn read<R: AsyncRead + Unpin, T: DeserializeOwned>(stream: &mut R) -> Result<T> {
    let len = stream.read_u32().await? as usize;
    ensure!(len <= MAX_FRAME, "消息超过本机传输上限");
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// 【共享服务】【身份校验】使用档案密钥和本次双向随机数生成指定方向的握手校验器，不传输密钥本身。
fn proof(key: &[u8; 32], nonce: &[u8; 64], role: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("固定长度密钥");
    mac.update(b"sai-app-server");
    mac.update(&VERSION.to_be_bytes());
    mac.update(role);
    mac.update(nonce);
    mac
}

/// 【共享服务】【建立连接】接收流、档案密钥和本端身份，双方分别验证对端后返回结果。
pub async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    key: &[u8; 32],
    server: bool,
) -> Result<()> {
    let mut nonce = [0; 64];
    let mut tag = [0; 32];
    if server {
        // 1. 【共享服务】【服务方】仅在协议匹配后发出本次挑战与服务端身份凭证
        ensure!(s.read_u32().await? == VERSION, "本机服务协议版本不一致");
        s.read_exact(&mut nonce[..32]).await?;
        rand::rngs::OsRng.fill_bytes(&mut nonce[32..]);
        s.write_all(&nonce[32..]).await?;
        s.write_all(&proof(key, &nonce, b"server").finalize().into_bytes())
            .await?;
        s.read_exact(&mut tag).await?;
        proof(key, &nonce, b"client").verify_slice(&tag)?;
        s.write_u32(VERSION).await?;
    } else {
        // 2. 【共享服务】【客户端】确认端口属于已发现的实例后才能发送私有配置
        rand::rngs::OsRng.fill_bytes(&mut nonce[..32]);
        s.write_u32(VERSION).await?;
        s.write_all(&nonce[..32]).await?;
        s.read_exact(&mut nonce[32..]).await?;
        s.read_exact(&mut tag).await?;
        proof(key, &nonce, b"server").verify_slice(&tag)?;
        s.write_all(&proof(key, &nonce, b"client").finalize().into_bytes())
            .await?;
        ensure!(s.read_u32().await? == VERSION, "本机服务未确认连接");
    }
    Ok(())
}
