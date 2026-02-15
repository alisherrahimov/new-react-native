// Test 1: Simple closure with 2 args
const add = (a: number, b: number) => a + b;
const r1 = add(3, 4);
console.log(r1);

// Test 2: Closure capturing outer variable
const x = 10;
const addX = (n: number) => n + x;
const r2 = addX(5);
console.log(r2);

// Test 3: Higher-order function (closure returning closure)
const makeAdder = (n: number) => {
  const inner = (m: number) => n + m;
  return inner;
};
const add5 = makeAdder(5);
const r3 = add5(7);
console.log(r3);

// Test 4: No-arg closure
const greet = () => 42;
const r4 = greet();
console.log(r4);

// Test 5: Closure in a loop (callback pattern)
let sum = 0;
const acc = (n: number) => {
  sum = sum + n;
  return sum;
};
const r5a = acc(1);
const r5b = acc(2);
const r5c = acc(3);
console.log(r5c);
