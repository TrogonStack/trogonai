def main : IO Unit := do
  IO.println "control started"
  (← IO.getStdout).flush
  IO.sleep 30000
