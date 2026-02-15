// Test try/catch in JIT
console.log("before try");

try {
  console.log("in try");
  throw "oops";
  console.log("after throw - should NOT print");
} catch (e) {
  console.log("caught:", e);
}

console.log("after try/catch");

// Test try/catch/finally
try {
  console.log("try2");
  throw "error2";
} catch (e) {
  console.log("caught2:", e);
} finally {
  console.log("finally ran");
}

console.log("done");
