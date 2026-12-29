// Code generated from spec/schema/decide-batch-output.schema.json by sdk/typescript/scripts/gen-wire-schemas.ts; DO NOT EDIT.

import { z } from "zod";
import { jsonValueSchema } from "../domain/types.js";

export const changeSourceSchema = z.enum(["a", "b", "both"]);
export type ChangeSource = z.infer<typeof changeSourceSchema>;

export const wireFieldChangeSchema = z.object({
  base_from_a: jsonValueSchema.optional(),
  base_from_b: jsonValueSchema.optional(),
  new_from_a: jsonValueSchema.optional(),
  new_from_b: jsonValueSchema.optional(),
  old_value: jsonValueSchema,
  path: z.string(),
  source: changeSourceSchema,
});
export type WireFieldChange = z.infer<typeof wireFieldChangeSchema>;

export const wireChangelogSchema = z.object({
  changes: z.array(wireFieldChangeSchema),
});
export type WireChangelog = z.infer<typeof wireChangelogSchema>;

export const wirePathValueSchema = z.object({
  path: z.string(),
  value: jsonValueSchema,
});
export type WirePathValue = z.infer<typeof wirePathValueSchema>;

export const decideOutputSchema = z.object({
  agreed_new: jsonValueSchema.optional(),
  canonical_id: z.string().optional(),
  changelog: wireChangelogSchema.optional(),
  conflicts: z.array(jsonValueSchema).optional(),
  error: z.string().optional(),
  push_a: z.array(wirePathValueSchema).optional(),
  push_b: z.array(wirePathValueSchema).optional(),
  resolved: z.array(wirePathValueSchema).optional(),
});
export type DecideOutput = z.infer<typeof decideOutputSchema>;
