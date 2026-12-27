import { createFileRoute } from "@tanstack/react-router";
import { AgentsPage } from "../components/workflows/AgentsPage";
export const Route = createFileRoute("/_chat/agents")({
  validateSearch: (
    raw: Record<string, unknown>,
  ): { env?: string; project?: string; tab?: string } => ({
    ...(typeof raw.env === "string" ? { env: raw.env } : {}),
    ...(typeof raw.project === "string" ? { project: raw.project } : {}),
    ...(typeof raw.tab === "string" ? { tab: raw.tab } : {}),
  }),
  component: AgentsPage,
});
