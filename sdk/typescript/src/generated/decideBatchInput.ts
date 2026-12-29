// Code generated from spec/schema/decide-batch-input.schema.json by sdk/typescript/scripts/gen-wire-schemas.ts; DO NOT EDIT.

import { z } from "zod";
import { jsonValueSchema } from "../domain/types.js";

export const decideInputSchema = z.object({
  a: jsonValueSchema,
  agreed: jsonValueSchema,
  b: jsonValueSchema,
  base_a: jsonValueSchema,
  base_b: jsonValueSchema,
  canonical_id: z.string(),
});
export type DecideInput = z.infer<typeof decideInputSchema>;
