export type User = { id: number; name: string };

const users: User[] = [
  { id: 1, name: "ana" },
  { id: 2, name: "bo" },
  { id: 3, name: "cy" },
];

export function allUsers(): User[] {
  return users.slice();
}

export function findUser(id: number): User | undefined {
  return users.find((u) => u.id === id);
}
