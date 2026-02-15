// Test JSON.stringify and JSON.parse
const obj = { name: "Alice", age: 30, active: true };
const json = JSON.stringify(obj);
console.log(json);

const arr = [1, 2, 3, "hello", true, null];
console.log(JSON.stringify(arr));

// Round-trip: parse back
const parsed = JSON.parse(json);
console.log(parsed.name);
console.log(parsed.age);
console.log(parsed.active);

// Parse array
const nums = JSON.parse("[10, 20, 30]");
console.log(nums);

// Nested object
const nested = JSON.parse('{"user":{"name":"Bob","scores":[95,87,100]}}');
console.log(nested.user.name);
console.log(nested.user.scores);
