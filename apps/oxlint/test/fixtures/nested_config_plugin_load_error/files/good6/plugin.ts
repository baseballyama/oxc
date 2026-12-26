import type { Plugin } from "#oxlint/plugins";

const plugin: Plugin = {
  meta: { name: "good6" },
  rules: {
    valid: { create: () => ({}) },
  },
};

export default plugin;
