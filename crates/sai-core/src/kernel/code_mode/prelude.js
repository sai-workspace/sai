(function (emit, scheduleTimer, clearNativeTimer, seedJson) {
    "use strict";
    const seed = JSON.parse(seedJson);
    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
    const stringify = JSON.stringify;
    const parse = JSON.parse;
    const pendingCalls = new Map();
    const pendingTimers = new Map();
    const values = Object.assign(Object.create(null), seed.store || {});
    const writes = Object.create(null);
    const exitSignal = Symbol("codex_code_mode_exit");
    let callSeq = 0;
    let timerSeq = 0;
    let finished = false;
    let outputBytes = 0;
    let outputItems = 0;
    let imageBytes = 0;
    let imageItems = 0;
    let drainWaiter = null;

    function maybeResolveDrain() {
        if (drainWaiter && pendingCalls.size === 0 && pendingTimers.size === 0) {
            const w = drainWaiter;
            drainWaiter = null;
            w.resolve();
        }
    }

    function waitForPendingWork() {
        if (pendingCalls.size === 0 && pendingTimers.size === 0) {
            return Promise.resolve();
        }
        return new Promise((resolve, reject) => {
            drainWaiter = { resolve, reject };
        });
    }

    function formatValue(value) {
        if (typeof value === "string") return value;
        try {
            const json = stringify(value);
            return json === undefined ? String(value) : json;
        } catch (_) {
            return String(value);
        }
    }

    /** 【内置内核】【脚本输出】按类型 kind 校验并发送 value，previewed 标记已有预览，无返回值。 */
    function pushOutput(kind, value, previewed) {
        const formatted = formatValue(value);
        if (kind === "image") {
            imageBytes += formatted.length;
            if (imageBytes > 32 * 1024 * 1024 || ++imageItems > 64) {
                throw new Error("Code Mode image output exceeds safety limit");
            }
        } else {
            outputBytes += formatted.length;
            if (outputBytes > 8 * 1024 * 1024 || ++outputItems > 50_000) {
                throw new Error("Code Mode output exceeds safety limit");
            }
        }
        emit(stringify({ type: "output", kind, value: formatted, previewed }));
    }

    /** 【内置内核】【图片输出】将图片块或地址 value 转成数据地址，previewed 仅用于嵌套回传，无返回值。 */
    function emitImageValue(value, previewed = false) {
        let url = typeof value === "string" ? value : value?.image_url;
        if (!url && value?.type === "image" && value?.data && value?.mimeType) {
            url = `data:${value.mimeType};base64,${value.data}`;
        }
        if (typeof url !== "string" || !/^data:image\/(png|jpeg|jpg|gif|webp|bmp);base64,[A-Za-z0-9+/=\r\n]+$/i.test(url)) {
            throw new Error("image() requires a base64 data:image/... URL or ImageContent block");
        }
        pushOutput("image", url, previewed);
    }

    /** 【内置内核】【嵌套回传】自动转发 value 中的图片，向脚本返回正文或原始结果。 */
    function unwrapNestedResult(value) {
        if (!value || typeof value !== "object" || value.__sai_multimodal__ !== true) {
            return value;
        }
        const images = Array.isArray(value.images) ? value.images : [];
        for (const item of images) {
            emitImageValue(item, item?.previewed === true);
        }
        const text = typeof value.text === "string" ? value.text : "";
        return text || `[${images.length} image(s) attached]`;
    }

    function callNestedTool(toolName, argsValue) {
        if (finished) {
            return Promise.reject(new Error("exec cell has already completed"));
        }
        if (++callSeq > 1024 || pendingCalls.size >= 128) {
            return Promise.reject(new Error("Code Mode nested tool call limit exceeded"));
        }
        const id = callSeq;
        const normalizedArgs = argsValue === undefined ? {} : argsValue;
        return new Promise((resolve, reject) => {
            pendingCalls.set(id, { resolve, reject });
            try {
                emit(stringify({
                    type: "tool_call",
                    id,
                    tool_name: toolName,
                    arguments: normalizedArgs
                }));
            } catch (err) {
                pendingCalls.delete(id);
                reject(err);
            }
        });
    }

    function deepFreeze(value, seen = new Set()) {
        if (value === null || (typeof value !== "object" && typeof value !== "function") || seen.has(value)) {
            return value;
        }
        seen.add(value);
        for (const desc of Object.values(Object.getOwnPropertyDescriptors(value))) {
            if ("value" in desc) deepFreeze(desc.value, seen);
            if (desc.get) deepFreeze(desc.get, seen);
            if (desc.set) deepFreeze(desc.set, seen);
        }
        return Object.freeze(value);
    }

    function exposeGlobal(name, value) {
        Object.defineProperty(globalThis, name, {
            value: deepFreeze(value),
            writable: false,
            configurable: false
        });
    }

    // 1. 组装全局 `tools` 代理对象（保留扁平标识符与原始名，并挂载树形命名空间别名 `tools.<ns>.<name>`）
    const toolsObj = Object.create(null);
    const nsNodes = new WeakSet();
    for (const entry of seed.catalog) {
        const invoker = (args) => callNestedTool(entry.tool_name, args).then(unwrapNestedResult);
        toolsObj[entry.js_name] = invoker;
        if (!(entry.tool_name in toolsObj)) {
            toolsObj[entry.tool_name] = invoker;
        }
    }
    for (const entry of seed.catalog) {
        const rawNs = typeof entry.namespace === "string" ? entry.namespace.trim() : "";
        if (!rawNs) continue;
        const segments = rawNs
            .split(".")
            .map((seg) => seg.trim().replace(/[^A-Za-z0-9_$]/g, "_"))
            .filter(Boolean);
        if (segments.length === 0) continue;

        let cursor = toolsObj;
        let canMount = true;
        for (const seg of segments) {
            if (seg in cursor) {
                if (!nsNodes.has(cursor[seg])) {
                    canMount = false;
                    break;
                }
            } else {
                const sub = Object.create(null);
                nsNodes.add(sub);
                cursor[seg] = sub;
            }
            cursor = cursor[seg];
        }
        if (!canMount) continue;

        const invoker = toolsObj[entry.js_name];
        if (!(entry.js_name in cursor)) {
            cursor[entry.js_name] = invoker;
        }
        if (!(entry.tool_name in cursor)) {
            cursor[entry.tool_name] = invoker;
        }
        const leafNs = segments[segments.length - 1];
        const prefix = leafNs + "_";
        if (entry.js_name.startsWith(prefix) && entry.js_name.length > prefix.length) {
            const shortName = entry.js_name.slice(prefix.length);
            if (!(shortName in cursor)) {
                cursor[shortName] = invoker;
            }
        }
    }
    exposeGlobal("tools", toolsObj);

    // 1.1 暴露只读 Heredoc 输入块映射（`// @input: name <<'END'` -> `inputs.<name>`）
    const inputsObj = Object.assign(Object.create(null), seed.inputs || {});
    exposeGlobal("inputs", inputsObj);

    // 2. 暴露对标 Codex 的 `ALL_TOOLS` 与 `describeTool` 辅助函数（含 namespace 元数据）
    exposeGlobal(
        "ALL_TOOLS",
        seed.catalog.map(({ js_name, namespace, description, signature }) => ({
            name: js_name,
            namespace: namespace || "",
            description,
            signature
        }))
    );
    exposeGlobal("describeTool", async (name) => {
        const found = seed.catalog.find((e) => e.js_name === name || e.tool_name === name);
        if (!found) return undefined;
        return {
            name: found.js_name,
            tool_name: found.tool_name,
            namespace: found.namespace || "",
            description: found.description,
            signature: found.signature,
            parameters: found.parameters
        };
    });

    // 3. 暴露对标 Codex 的全局输出、通知、主动 yield、定时器与会话持久化存储原语
    exposeGlobal("text", (value) => pushOutput("text", value));
    exposeGlobal("image", (value) => emitImageValue(value));
    exposeGlobal("notify", (value) => {
        emit(stringify({ type: "notify", value: formatValue(value) }));
    });
    exposeGlobal("yield_control", () => {
        emit(stringify({ type: "yield_control" }));
    });
    exposeGlobal("exit", () => {
        throw exitSignal;
    });
    exposeGlobal("console", {
        log: (...args) => pushOutput("text", args.map(formatValue).join(" ")),
        info: (...args) => pushOutput("text", args.map(formatValue).join(" ")),
        warn: (...args) => pushOutput("text", args.map(formatValue).join(" ")),
        error: (...args) => pushOutput("text", args.map(formatValue).join(" ")),
        debug: (...args) => pushOutput("text", args.map(formatValue).join(" "))
    });
    exposeGlobal("load", (key) => {
        if (typeof key !== "string") throw new Error("load(key) requires a string key");
        return key in values ? parse(stringify(values[key])) : undefined;
    });
    exposeGlobal("store", (key, value) => {
        if (typeof key !== "string" || key.length === 0 || key.length > 512) {
            throw new Error("store(key, value) requires a non-empty string key (<=512 chars)");
        }
        const existed = key in values;
        const previous = values[key];
        const encoded = value === undefined ? undefined : stringify(value);
        if (value !== undefined && encoded === undefined) {
            throw new Error("store() requires a JSON-serializable value");
        }
        if (encoded && encoded.length > 262_144) {
            throw new Error("store() value exceeds 256 KiB per-key limit");
        }
        if (encoded === undefined) {
            delete values[key];
        } else {
            values[key] = parse(encoded);
        }
        if (stringify(values).length > 1_048_576) {
            if (existed) values[key] = previous;
            else delete values[key];
            throw new Error("Code Mode session store exceeds 1 MiB total limit");
        }
        writes[key] = encoded === undefined ? null : { value: values[key] };
    });
    exposeGlobal("setTimeout", (callback, delayMs = 0) => {
        if (typeof callback !== "function") {
            throw new Error("setTimeout requires a callback function");
        }
        const id = ++timerSeq;
        const delay = Math.max(0, Math.min(600_000, Number(delayMs) || 0));
        pendingTimers.set(id, callback);
        scheduleTimer(id, delay);
        return id;
    });
    exposeGlobal("clearTimeout", (id) => {
        if (pendingTimers.delete(Number(id))) {
            clearNativeTimer(Number(id));
            maybeResolveDrain();
        }
    });

    // 4. 冻结全部内置全局原型防止沙箱逃逸与原型污染
    for (const name of Object.getOwnPropertyNames(globalThis)) {
        const desc = Object.getOwnPropertyDescriptor(globalThis, name);
        if (name !== "globalThis" && desc && "value" in desc) {
            deepFreeze(desc.value);
            if (desc.configurable) {
                Object.defineProperty(globalThis, name, {
                    ...desc,
                    writable: false,
                    configurable: false
                });
            }
        }
    }
    deepFreeze(AsyncFunction);

    return {
        async run(code) {
            try {
                const value = await new AsyncFunction('"use strict";\n' + code)();
                if (value !== undefined) {
                    pushOutput("text", value);
                }
                await waitForPendingWork();
                finished = true;
                pendingTimers.clear();
                return stringify({ error: null, writes });
            } catch (err) {
                finished = true;
                drainWaiter = null;
                pendingTimers.clear();
                if (err === exitSignal) {
                    return stringify({ error: null, writes });
                }
                const message = err && err.stack ? `${err}\n${err.stack}` : String(err);
                return stringify({ error: message, writes: {} });
            }
        },
        resolveTool(replyJson) {
            const reply = parse(replyJson);
            const slot = pendingCalls.get(reply.id);
            if (!slot) return;
            pendingCalls.delete(reply.id);
            if (reply.ok) {
                slot.resolve(reply.value);
            } else {
                slot.reject(new Error(reply.error || "nested tool execution failed"));
            }
            maybeResolveDrain();
        },
        fireTimer(id) {
            const cb = pendingTimers.get(id);
            if (!cb) return;
            pendingTimers.delete(id);
            if (!finished) {
                try {
                    cb();
                } catch (err) {
                    if (drainWaiter) {
                        const w = drainWaiter;
                        drainWaiter = null;
                        w.reject(err);
                    } else {
                        throw err;
                    }
                    return;
                }
            }
            maybeResolveDrain();
        },
        pendingWorkCount() {
            return pendingCalls.size + pendingTimers.size;
        }
    };
})
