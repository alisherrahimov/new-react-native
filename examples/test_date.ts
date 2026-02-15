// Minimal Date.now() test - no loop
const t1 = Date.now();
console.log(t1);
const t2 = Date.now();
console.log(t2);
console.log(t2 - t1);
