interface Vars {
  live: boolean;
  ask: number;
  sq: number;
  relayed: number[];
  ans: unknown;
}

export const title = "A child's ask, relayed by its spawner to the user";

export const state = (v: Vars) => {
  const child = !v.live ? "child gone" : v.ask !== 0 ? `child asking (#${v.ask})` : "child not asking";
  const question =
    v.sq === 0 ? "" : v.live && v.sq === v.ask ? ", user asked" : ", user asked about an ended ask";
  return `${child}${question}`;
};

export const group = (v: Vars) => (v.sq !== 0 && !(v.live && v.sq === v.ask) ? "stuck" : "ok");

export const colors = { ok: "blue", stuck: "orange" };

const labels: Record<string, string> = {
  Raise: "the child asks",
  OwnTab: "the person answers in the child's tab",
  ExitChild: "the child exits",
  Halt: "the spawner (or the Lead) kills or interrupts the child",
  CloseCut: "the interrupted turn closes",
  WorkerStep: "the notice worker reads an event",
  Lag: "the notice worker falls behind and resyncs",
  DeliverAsk: "the ask's notice reaches the spawner",
  PostSend: "the delivery re-checks the ask and takes its ended relay",
  Tell: "the delivery tells the spawner the relayed ask ended",
  DeliverSettled: "an 'it was answered' notice reaches the spawner",
  DeliverEnd: "the turn end of the close that left the ask open reaches the spawner",
  DeliverReply: "a plain 'finished its turn' notice reaches the spawner",
  RelayToUser: "the spawner asks the user for the child",
  CheckRelayQuestion: "the worker checks the spawner's new question",
  UserAnswers: "the user answers the spawner",
  AnswerLands: "the spawner's answer reaches the child",
  TabClose: "the person closes the child's tab",
  Restart: "the server restarts",
  Done: "everything settles",
};

export const step = (action: string) => labels[action] ?? action;
