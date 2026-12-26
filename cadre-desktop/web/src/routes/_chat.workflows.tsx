import { createFileRoute } from "@tanstack/react-router";
import { WorkflowsPage } from "../components/workflows/WorkflowsPage";
export const Route = createFileRoute("/_chat/workflows")({
  validateSearch: (raw: Record<string, unknown>): { env?: string; run?: string } => ({
    ...(typeof raw.env === "string" ? { env: raw.env } : {}),
    ...(typeof raw.run === "string" ? { run: raw.run } : {}),
  }),
  component: WorkflowsPage,
});
