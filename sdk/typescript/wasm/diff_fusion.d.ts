/* tslint:disable */
/* eslint-disable */
export function merge_batch(changelog: string, policy_doc: string, ctx: string): string;
export function merge_field(change: string, policy_ref: string, ctx: string): string;
export function transform_to_cif(source: string, schema: string, format_id: string): string;
export function resolve(ancestor: string, changelog: string, policy_doc: string, ctx: string): string;
export function fuse(ancestor: string, a: string, b: string, policy_doc: string, ctx: string): string;
export function transform_from_cif(cif: string, schema: string, format_id: string): string;
export function decide_batch(items: string, policy_doc: string, ctx: string): string;
export function idempotency_key_hex(canonical_id: string, target_system: string, operation: string, expect_version: string, payload: string): string;
export function compare_json(a: string, b: string): string;
export function three_way_diff(ancestor: string, a: string, b: string): string;
export function canonical_json(doc: string): string;
export function three_way_diff_split(agreed: string, base_a: string, a: string, base_b: string, b: string): string;
