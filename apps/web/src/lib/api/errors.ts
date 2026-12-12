/** 网关错误仅携带状态码，不把服务端报文或设备信息带入错误提示。 */
export class GatewayError extends Error {
  /** 按 HTTP 状态码构造请求错误，网络中断使用 0。 */
  constructor(readonly status: number) {
    super(`Gateway HTTP ${status}`);
    this.name = "GatewayError";
  }
}
