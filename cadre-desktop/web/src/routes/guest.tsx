import { createFileRoute, useLocation } from "@tanstack/react-router";

import { AgentInboxPage } from "../components/guest/AgentInboxPage";
import { GuestPage } from "../components/guest/GuestPage";

export const Route = createFileRoute("/guest")({
  component: GuestEntry,
});

function GuestEntry() {
  const search = useLocation({ select: (location) => location.searchStr });
  if (
    window.location.hostname === "127.0.0.1" &&
    new URLSearchParams(search).get("inbox") === "1"
  ) {
    return <AgentInboxPage />;
  }
  return <GuestPage />;
}
