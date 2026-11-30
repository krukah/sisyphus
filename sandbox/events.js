// pi --mode json on stdin -> a compact, readable log on stdout: the model's
// text, each tool call, and the start of each tool result. Drops the token
// stream (message_update), which is most of the volume.
const rl = require("readline").createInterface({ input: process.stdin });
const cut = (s, n) => (s.length > n ? s.slice(0, n) + ` …(+${s.length - n})` : s);
let calls = 0;
rl.on("line", (line) => {
  let e;
  try { e = JSON.parse(line); } catch { if (line.trim()) console.log(line); return; }
  if (e.type !== "message_end" || !e.message) return;
  const m = e.message;
  const parts = Array.isArray(m.content) ? m.content : [{ type: "text", text: String(m.content ?? "") }];
  if (m.role === "assistant") {
    for (const c of parts) {
      if (c.type === "text" && c.text.trim()) console.log(c.text.trim());
      if (c.type === "toolCall") {
        calls++;
        console.log(`→ ${c.name} ${cut(JSON.stringify(c.arguments ?? {}), 600)}`);
      }
    }
    if (m.stopReason === "error" || m.stopReason === "length") {
      console.log(`✖ model ${m.stopReason}: ${m.errorMessage ?? "output cut at the token limit"}`);
    }
  } else if (m.role === "toolResult") {
    const text = parts.filter((c) => c.type === "text").map((c) => c.text).join("\n");
    console.log(`← ${m.isError ? "error " : ""}${cut(text.trim(), 800)}`);
  }
});
rl.on("close", () => console.log(`SISYPHUS_TOOL_CALLS=${calls}`));
