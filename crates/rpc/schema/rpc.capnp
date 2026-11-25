@0xa7b2f1374d2697e9;

# What a client may ask of the daemon.
interface Rpc {
  # Queue an on-chain operation.
  addIntent @0 (operation :OnChainOperation) -> (id :UInt64);

  # Every queued intent, in id order.
  listIntents @1 () -> (intents :List(Intent));

  # Stop the daemon once this connection closes.
  shutdown @2 () -> ();
}

# A transaction the user wants made: these coins spent and these outputs created.
struct OnChainOperation {
  spentInputs @0 :List(OutPoint);
  createdOutputs @1 :List(TxOut);
}

struct OutPoint {
  # 32 bytes, in consensus encoding.
  txid @0 :Data;
  vout @1 :UInt32;
}

struct TxOut {
  scriptPubkey @0 :Data;
  amountSat @1 :UInt64;
}

struct Intent {
  id @0 :UInt64;
  operation @1 :OnChainOperation;
}
