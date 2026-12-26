import type { Plugin } from "#oxlint/plugins";

const plugin: Plugin = {
  meta: { name: "bad" },
  rules: {
    valid: { create: () => ({}) },
    invalid: {
      // @ts-expect-error - Invalid on purpose. `valid` must not stay registered when this rule fails.
      meta: { fixable: "oops" },
      create: () => ({}),
    },
  },
};

export default plugin;
