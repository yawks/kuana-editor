import { Plugin } from "@opencode/plugin";
import { fileURLToPath } from "node:url";
import { setupRememberModel } from "./remember-model.mjs";

export default Plugin.define({
  id: "kuana.remember-model",
  setup(ctx) {
    const root = fileURLToPath(new URL("../../../", import.meta.url));
    return setupRememberModel(ctx, root);
  },
});
