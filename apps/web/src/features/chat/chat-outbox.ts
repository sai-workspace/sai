// 【网页对话】【待确认消息】每个配对设备和机器人只保留最近一次尚未收到回执的消息，禁止自动重发。
import type { Draft } from "./chat-composer";

const storeName = "messages";
interface Pending {
  savedAt: number;
  draft: Draft;
}

/** 【网页对话】【消息编号】无参数，返回可跨连接重试的随机标识。 */
export function newMessageId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (n) =>
    n.toString(16).padStart(2, "0"),
  ).join("");
}

/** 【网页对话】【暂存消息】接收当前设备和机器人组成的键、待保存消息或删除条件，返回可供人工重试的内容。 */
export async function outbox(
  key: string,
  save?: Draft,
  remove?: string,
): Promise<Draft | undefined> {
  // 1. 浏览器禁用存储时按内存草稿继续工作，不让本地数据库阻塞发送
  const operation = new Promise<Draft | undefined>((resolve, reject) => {
    const open = indexedDB.open("sai-bot-outbox", 1);
    open.onupgradeneeded = () => open.result.createObjectStore(storeName);
    open.onerror = () => reject(open.error);
    open.onblocked = () => resolve(undefined);
    open.onsuccess = () => {
      const db = open.result;
      const transaction = db.transaction(storeName, "readwrite");
      const store = transaction.objectStore(storeName);
      let pending: Draft | undefined;
      transaction.oncomplete = () => {
        db.close();
        resolve(pending);
      };
      transaction.onabort = () => {
        db.close();
        reject(transaction.error);
      };
      if (save) {
        store.put({ draft: save, savedAt: Date.now() }, key);
        return;
      }
      // 2. 回执只能删除相同编号的记录，防止另一个标签页的确认清掉新消息
      const read = store.get(key);
      read.onsuccess = () => {
        const row = read.result as Pending | undefined;
        if (!row?.draft?.retryId) return;
        if (row.draft.retryId === remove || Date.now() - row.savedAt > 86400000)
          store.delete(key);
        else pending = row.draft;
      };
    };
  });
  return Promise.race([
    operation.catch(() => undefined),
    new Promise<undefined>((resolve) =>
      setTimeout(() => resolve(undefined), 350),
    ),
  ]);
}
