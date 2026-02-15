// Test optional chaining, nullish coalescing, and/or
const obj = { name: "hello", nested: { value: 42 } };

// Optional chaining
const x = obj?.name;
console.log(x);

// Nullish coalescing
const a: any = null;
const b = a ?? "fallback";
console.log(b);

const c = "exists";
const d = c ?? "fallback";
console.log(d);

// And operator
const t = true;
const f = false;
console.log(t && "yes");
console.log(f && "yes");

// Or operator
console.log(f || "default");
console.log(t || "default");
