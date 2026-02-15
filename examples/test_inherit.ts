// Test class inheritance with extends + super
class Animal {
  name: string;

  constructor(name: string) {
    this.name = name;
  }

  speak(): string {
    return this.name + " makes a noise";
  }
}

class Dog extends Animal {
  breed: string;

  constructor(name: string, breed: string) {
    super(name);
    this.breed = breed;
  }

  speak(): string {
    return this.name + " barks";
  }

  info(): string {
    return this.name + " is a " + this.breed;
  }
}

const a = new Animal("Cat");
console.log(a.speak());

const d = new Dog("Rex", "Labrador");
console.log(d.speak());
console.log(d.info());
console.log(d.name);
console.log(d.breed);
