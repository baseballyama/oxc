import type { Plugin } from "#oxlint/plugins";

const plugin: Plugin = {
  meta: { name: "good5" },
  rules: {
    valid: { create: () => ({}) },
  },
};

export default plugin;
