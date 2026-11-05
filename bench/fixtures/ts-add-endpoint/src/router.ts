export type Reply = { status: number; body: Record<string, unknown> };
export type Handler = () => Reply;

export const routes: Record<string, Handler> = {
  "GET /version": () => ({ status: 200, body: { version: "1.0.0" } }),
};

export function handle(key: string): Reply {
  const h = routes[key];
  return h ? h() : { status: 404, body: { error: "not found" } };
}
