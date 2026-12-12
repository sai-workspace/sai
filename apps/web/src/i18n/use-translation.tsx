import { Fragment, useSyncExternalStore, type ReactNode } from "react";

import {
  getTranslation,
  subscribeToLanguage,
  type Translation,
} from "./language";
import {
  formatMessageParts,
  type Message,
  type MessageSource,
  type MessageTags,
  type MessageValues,
} from "./messages";

/** 无参数，返回随语言变化更新的翻译快照。 */
export function useTranslation(): Translation {
  return useSyncExternalStore(
    subscribeToLanguage,
    getTranslation,
    getTranslation,
  );
}

/** 无参数，返回当前语言的翻译函数。 */
export function useT() {
  return useTranslation().t;
}

type RichMessageProps<S extends MessageSource> = {
  message: Message<S>;

  tags: Readonly<Record<MessageTags<S>, (text: string) => ReactNode>>;
} & ([keyof MessageValues<S>] extends [never]
  ? { values?: undefined }
  : { values: MessageValues<S> });

/** 根据消息、标签渲染器和插值参数返回富文本片段。 */
export function RichMessage<S extends MessageSource>({
  message,
  tags,
  values,
}: RichMessageProps<S>) {
  const { catalog, language } = useTranslation();
  const render: Readonly<
    Record<string, ((text: string) => ReactNode) | undefined>
  > = tags;
  return formatMessageParts(message, language, catalog, values).map(
    (part, index) => (
      <Fragment key={index}>
        {part.tag ? (render[part.tag]?.(part.text) ?? part.text) : part.text}
      </Fragment>
    ),
  );
}
