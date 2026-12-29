// Code generated from spec/schema/policy-config.schema.json by sdk/typescript/scripts/gen-wire-schemas.ts; DO NOT EDIT.

import { z } from "zod";

export const transitionRefSchema = z.object({
  from: z.string(),
  to: z.string(),
});
export type TransitionRef = z.infer<typeof transitionRefSchema>;

export const fieldOwnerSchema = z.enum(["A", "B"]);
export type FieldOwner = z.infer<typeof fieldOwnerSchema>;

export const onAddedSchema = z.enum(["Include", "Exclude"]);
export type OnAdded = z.infer<typeof onAddedSchema>;

export const onBothAddedSchema = z.enum(["Escalate", "Merge"]);
export type OnBothAdded = z.infer<typeof onBothAddedSchema>;

export const onBothChangedSchema = z.enum(["Escalate", "OwnedByA", "OwnedByB", "Union"]);
export type OnBothChanged = z.infer<typeof onBothChangedSchema>;

export const onRemovedSchema = z.enum(["Remove", "EscalateIfChanged"]);
export type OnRemoved = z.infer<typeof onRemovedSchema>;

export interface SetByKeyRef {
  a_anchor: string;
  b_anchor: string;
  field_owner: FieldOwner;
  identity: string[];
  nested: Record<string, SetByKeyRef>;
  on_added_in_a: OnAdded;
  on_added_in_b: OnAdded;
  on_both_added: OnBothAdded;
  on_both_changed: OnBothChanged;
  on_removed_in_a: OnRemoved;
  on_removed_in_b: OnRemoved;
}

export const setByKeyRefSchema: z.ZodType<SetByKeyRef> = z.lazy(() =>
  z.strictObject({
    a_anchor: z.string(),
    b_anchor: z.string(),
    field_owner: fieldOwnerSchema.default("A"),
    identity: z.array(z.string()),
    nested: z.record(z.string(), setByKeyRefSchema).default({}),
    on_added_in_a: onAddedSchema.default("Include"),
    on_added_in_b: onAddedSchema.default("Include"),
    on_both_added: onBothAddedSchema.default("Escalate"),
    on_both_changed: onBothChangedSchema.default("Escalate"),
    on_removed_in_a: onRemovedSchema.default("EscalateIfChanged"),
    on_removed_in_b: onRemovedSchema.default("EscalateIfChanged"),
  }),
);

export const mergePolicyRefSchema = z.discriminatedUnion("kind", [
  z.strictObject({
    kind: z.literal("owned_by"),
    system: z.string(),
  }),
  z.strictObject({
    kind: z.literal("additive"),
  }),
  z.strictObject({
    kind: z.literal("append"),
  }),
  z.strictObject({
    kind: z.literal("state_machine"),
    transitions: z.array(transitionRefSchema),
  }),
  z.strictObject({
    kind: z.literal("last_write_wins"),
    reason: z.string(),
    timestamp_a: z.number().int().nonnegative(),
    timestamp_b: z.number().int().nonnegative(),
  }),
  z.strictObject({
    a_anchor: z.string(),
    b_anchor: z.string(),
    field_owner: fieldOwnerSchema.default("A"),
    identity: z.array(z.string()),
    kind: z.literal("set_by_key"),
    nested: z.record(z.string(), setByKeyRefSchema).default({}),
    on_added_in_a: onAddedSchema.default("Include"),
    on_added_in_b: onAddedSchema.default("Include"),
    on_both_added: onBothAddedSchema.default("Escalate"),
    on_both_changed: onBothChangedSchema.default("Escalate"),
    on_removed_in_a: onRemovedSchema.default("EscalateIfChanged"),
    on_removed_in_b: onRemovedSchema.default("EscalateIfChanged"),
  }),
]);
export type MergePolicyRef = z.infer<typeof mergePolicyRefSchema>;
