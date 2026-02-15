// Test: Promise constructor
let p1 = new Promise((resolve, reject) => {
  resolve(42);
});
p1.then((val) => {
  console.log("Promise constructor resolve:", val);
});

let p2 = new Promise((resolve, reject) => {
  reject("error!");
});
p2.catch((err) => {
  console.log("Promise constructor reject:", err);
});

// Test: Promise.all
let a = Promise.resolve(1);
let b = Promise.resolve(2);
let c = Promise.resolve(3);
Promise.all([a, b, c]).then((results) => {
  console.log("Promise.all results length:", results.length);
  console.log("Promise.all[0]:", results[0]);
  console.log("Promise.all[1]:", results[1]);
  console.log("Promise.all[2]:", results[2]);
});

// Test: Promise.all with rejection
let d = Promise.resolve(10);
let e = Promise.reject("fail");
Promise.all([d, e]).catch((err) => {
  console.log("Promise.all rejected:", err);
});

// Test: Promise.race
let fast = Promise.resolve("first");
let slow = Promise.resolve("second");
Promise.race([fast, slow]).then((winner) => {
  console.log("Promise.race winner:", winner);
});

// Test: Promise.allSettled
let ok = Promise.resolve(100);
let bad = Promise.reject("oops");
Promise.allSettled([ok, bad]).then((results) => {
  console.log("allSettled length:", results.length);
  console.log("allSettled[0] status:", results[0].status);
  console.log("allSettled[0] value:", results[0].value);
  console.log("allSettled[1] status:", results[1].status);
  console.log("allSettled[1] reason:", results[1].reason);
});
