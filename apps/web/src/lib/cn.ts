export type ClassValue = string | false | null | undefined;

/** 接收可选类名，返回以空格连接的有效类名。 */
export function cn(...values: ClassValue[]): string {
  return values.filter(Boolean).join(" ");
}
