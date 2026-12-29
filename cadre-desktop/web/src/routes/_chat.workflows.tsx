import { createFileRoute, redirect } from "@tanstack/react-router";

// Older clients saved this location as the home of agent runs.
export const Route = createFileRoute("/_chat/workflows")({
  beforeLoad: () => {
    throw redirect({ to: "/agents", replace: true });
  },
});
