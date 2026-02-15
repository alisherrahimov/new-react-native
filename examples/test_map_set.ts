// Test Map operations
const m = new Map();
m.set("a", 1);
m.set("b", 2);
m.set("c", 3);

console.log(m.get("a")); // 1
console.log(m.get("b")); // 2
console.log(m.has("a")); // true
console.log(m.has("z")); // false
console.log(m.size); // 3

m.delete("b");
console.log(m.size); // 2
console.log(m.has("b")); // false

m.set("a", 99);
console.log(m.get("a")); // 99

m.clear();
console.log(m.size); // 0

// Test Set operations
const s = new Set();
s.add(10);
s.add(20);
s.add(30);
s.add(20); // duplicate - should be ignored

console.log(s.has(10)); // true
console.log(s.has(99)); // false
console.log(s.size); // 3

s.delete(20);
console.log(s.size); // 2
console.log(s.has(20)); // false

s.clear();
console.log(s.size); // 0
