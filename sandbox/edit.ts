// pi's built-in `edit` takes `edits: [{oldText, newText}]`, an array of
// objects. qwen3-coder can't write that in its XML tool-call format: it nests
// `<parameter=oldText>` inside `<parameter=edits>`, Ollama's parser fails
// ("XML syntax error ... unexpected EOF") and ends the stream with no
// finish_reason, so every edit attempt dies and pi gives up after 3 retries.
// This replaces `edit` with flat string parameters and runs the built-in.
import { createEditTool, type ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

export default function (pi: ExtensionAPI) {
  pi.registerTool({
    name: "edit",
    label: "Edit",
    description:
      "Replace one exact piece of text in a file. oldText must match the file exactly (including " +
      "whitespace) and occur exactly once; keep it short. For several changes, call edit several times.",
    parameters: Type.Object({
      path: Type.String({ description: "Path to the file to edit (relative or absolute)" }),
      oldText: Type.String({ description: "Exact text to replace; must be unique in the file" }),
      newText: Type.String({ description: "Text to put in its place" }),
    }),
    async execute(id, params, signal, onUpdate, ctx) {
      const { path, oldText, newText } = params;
      return createEditTool(ctx.cwd).execute(id, { path, edits: [{ oldText, newText }] }, signal, onUpdate);
    },
  });
}
