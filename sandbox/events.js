// pi --mode json on stdin -> a compact, readable log on stdout: the model's
// text, each tool call, and the start of each tool result. Drops the token
// stream (message_update), which is most of the volume.
const rl = require("readline").createInterface({ input: process.stdin });
const cut = (s, n) => (s.length > n ? s.slice(0, n) + ` …(+${s.length - n})` : s);
let calls = 0;
// A model stuck in a loop (the same call again and again, or `echo "TASK
// COMPLETED"` over and over, seen for 30+ minutes) only burns the timeout.
// Exiting closes the pipe; pi dies on EPIPE and the attempt is verified as is.
const recent = [];
const echoOnly = (c) => c.name === "bash" && /^(cd \S+ *&& *)?echo\b[^|;&><]*$/.test(String(c.arguments?.command ?? "").trim());
const stuck = () => {
  const n = recent.length;
  if (n >= 6 && recent.slice(-6).every((c) => c.key === recent[n - 1].key)) return "the same tool call 6 times in a row";
  if (n >= 6 && recent.slice(-6).every((c) => c.echo)) return "6 echo-only bash calls in a row";
  return null;
};
const stop = (why) => {
  console.log(`✖ stopped: ${why}`);
  console.log(`SISYPHUS_TOOL_CALLS=${calls}`);
  process.exit(0);
};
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
        recent.push({ key: c.name + JSON.stringify(c.arguments ?? {}), echo: echoOnly(c) });
        const why = stuck();
        if (why) stop(why);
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
