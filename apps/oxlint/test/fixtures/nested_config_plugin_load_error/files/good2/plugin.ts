import type { Plugin } from "#oxlint/plugins";

const plugin: Plugin = {
  meta: { name: "good2" },
  rules: {
    valid: { create: () => ({}) },
  },
};

export default plugin;
