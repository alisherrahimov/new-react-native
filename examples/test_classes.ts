// Test classes with this binding
class Animal {
  name: string;
  sound: string;

  constructor(name: string, sound: string) {
    this.name = name;
    this.sound = sound;
  }

  speak(): string {
    return this.name + " says " + this.sound;
  }
}

const cat = new Animal("Cat", "meow");
console.log(cat.speak());

const dog = new Animal("Dog", "woof");
console.log(dog.speak());

// Test accessing fields directly
console.log(cat.name);
console.log(dog.sound);
