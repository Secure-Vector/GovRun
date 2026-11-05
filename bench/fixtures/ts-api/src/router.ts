import { allUsers } from "./users.ts";

export type Reply = { status: number; body: Record<string, unknown> };
export type Handler = () => Reply;

export const routes: Record<string, Handler> = {
  "GET /version": () => ({ status: 200, body: { version: "1.0.0" } }),
  "GET /users": () => ({ status: 200, body: { users: allUsers() } }),
};

export function handle(key: string): Reply {
  if (key.trim() === "") {
    return { status: 400, body: { error: "bad request" } };
  }
  const h = routes[key];
  return h ? h() : { status: 404, body: { error: "not found" } };
}
