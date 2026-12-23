/**
 * JSON ↔ Amazon Ion for the filesystem store's optional Ion
 * formats (needs the optional `ion-js` peer dependency). JSON stays the
 * format of the kernel and the vectors; Ion is a storage encoding only.
 *
 * Without a schema, JSON maps to Ion one to one: safe integers to `int`,
 * other numbers to `float`, strings to `string`, and so on. A CIF schema
 * (the `cif_schema` object: field → `{type, children?, element?}`) adds
 * types:
 * - `decimal`: a decimal string (`-?digits.digits`) → Ion `decimal`.
 * - `datetime`: a timestamp string → Ion `timestamp` (UTC as `Z`).
 * - `null` → a typed null (`null.decimal`, `null.string`, …).
 *
 * A string converts only if Ion prints it back unchanged, so the mapping
 * never loses digits or guesses a date. Reading maps `decimal` and
 * `timestamp` back to their text and every typed null to `null`.
 * Mirrors Rust `adapters::ion_codec`.
 */
import {
  type IonType,
  IonTypes,
  type Reader,
  type Writer,
  makeBinaryWriter,
  makeReader,
  makeTextWriter,
} from "ion-js";
import type { JsonValue } from "../domain/types.js";

export type IonFormat = "IonText" | "IonBinary";

/** Encode `value` as Ion. `schema` is a `cif_schema` object. */
export function jsonToIon(value: JsonValue, format: IonFormat, schema?: JsonValue): Uint8Array {
  return encode(
    value,
    schema === undefined ? undefined : { type: "object", children: schema },
    format,
  );
}

/** `value` in `format`, typed by the field definition `def`. */
export function encode(
  value: JsonValue,
  def: JsonValue | undefined,
  format: IonFormat,
): Uint8Array {
  const w = format === "IonText" ? makeTextWriter() : makeBinaryWriter();
  write(w, value, def);
  w.close();
  return w.getBytes();
}

/** Decode one Ion value (text or binary) as JSON. */
export function ionToJson(bytes: Uint8Array): JsonValue {
  const r = makeReader(bytes);
  if (r.next() === null) throw new Error("ion: empty document");
  return read(r);
}

const NULL_TYPES: Record<string, IonType> = {
  decimal: IonTypes.DECIMAL,
  datetime: IonTypes.TIMESTAMP,
  string: IonTypes.STRING,
  number: IonTypes.FLOAT,
  boolean: IonTypes.BOOL,
  array: IonTypes.LIST,
  object: IonTypes.STRUCT,
};

function field(def: JsonValue | undefined, key: string): JsonValue | undefined {
  return typeof def === "object" && def !== null && !Array.isArray(def) ? def[key] : undefined;
}

function write(w: Writer, v: JsonValue, def: JsonValue | undefined): void {
  const ty = field(def, "type");
  if (v === null) w.writeNull((typeof ty === "string" && NULL_TYPES[ty]) || IonTypes.NULL);
  else if (typeof v === "boolean") w.writeBoolean(v);
  else if (typeof v === "number") Number.isSafeInteger(v) ? w.writeInt(v) : w.writeFloat64(v);
  else if (typeof v === "string") writeString(w, v, ty);
  else if (Array.isArray(v)) {
    const el = field(def, "element");
    w.stepIn(IonTypes.LIST);
    for (const x of v) write(w, x, el);
    w.stepOut();
  } else {
    const children = field(def, "children");
    w.stepIn(IonTypes.STRUCT);
    for (const [k, x] of Object.entries(v)) {
      w.writeFieldName(k);
      write(w, x, field(children, k));
    }
    w.stepOut();
  }
}

function writeString(w: Writer, s: string, ty: JsonValue | undefined): void {
  if (ty === "decimal" && /^-?\d+\.\d+$/.test(s)) {
    const r = one(s);
    const d = r?.type() === IonTypes.DECIMAL ? r.decimalValue() : null;
    if (d !== null && d !== undefined && d.toString() === s) {
      w.writeDecimal(d);
      return;
    }
  } else if (ty === "datetime") {
    const r = one(s);
    const t = r?.type() === IonTypes.TIMESTAMP ? r.timestampValue() : null;
    if (t !== null && t !== undefined && t.toString() === s) {
      w.writeTimestamp(t);
      return;
    }
  }
  w.writeString(s);
}

/** A reader on `s`'s single unannotated Ion value, if it has exactly one. */
function one(s: string): Reader | undefined {
  try {
    const r = makeReader(s);
    if (r.next() === null || r.annotations().length > 0 || r.isNull()) return undefined;
    // The value must be the whole string: a second read finds nothing.
    const check = makeReader(s);
    check.next();
    if (check.next() !== null) return undefined;
    return r;
  } catch {
    return undefined;
  }
}

function read(r: Reader): JsonValue {
  const t = r.type();
  if (t === null || r.isNull()) return null;
  switch (t) {
    case IonTypes.BOOL:
      return r.booleanValue() as boolean;
    case IonTypes.INT:
    case IonTypes.FLOAT:
      return r.numberValue() as number;
    case IonTypes.DECIMAL:
      return String(r.decimalValue());
    case IonTypes.TIMESTAMP:
      return String(r.timestampValue());
    case IonTypes.STRING:
    case IonTypes.SYMBOL:
      return r.stringValue() as string;
    case IonTypes.LIST:
    case IonTypes.SEXP: {
      const out: JsonValue[] = [];
      r.stepIn();
      while (r.next() !== null) out.push(read(r));
      r.stepOut();
      return out;
    }
    case IonTypes.STRUCT: {
      const out: { [k: string]: JsonValue } = {};
      r.stepIn();
      while (r.next() !== null) out[r.fieldName() as string] = read(r);
      r.stepOut();
      return out;
    }
    default:
      throw new Error(`ion: ${t.name} has no JSON form`);
  }
}
