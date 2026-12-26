import type { Plugin } from "#oxlint/plugins";

const plugin: Plugin = {
  meta: { name: "good4" },
  rules: {
    valid: { create: () => ({}) },
  },
};

export default plugin;
