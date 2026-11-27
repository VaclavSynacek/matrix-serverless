mock_provider "aws" {}

variables {
  name = "restore-rehearsal"
}

run "restore_to_new_table" {
  command = plan
  variables {
    restore = { source_name = "matrix-original", at = "2026-01-01T00:00:00Z" }
  }
  assert {
    condition = (
      aws_dynamodb_table.matrix.restore_source_name == "matrix-original" &&
      aws_dynamodb_table.matrix.restore_date_time == "2026-01-01T00:00:00Z" &&
      aws_dynamodb_table.matrix.name == "restore-rehearsal"
    )
    error_message = "The restored copy must have its own table name and use the requested restore point."
  }
}

run "reject_source_as_destination" {
  command = plan
  variables {
    restore = { source_name = "restore-rehearsal", at = "2026-01-01T00:00:00Z" }
  }
  expect_failures = [aws_dynamodb_table.matrix]
}

run "reject_malformed_restore_time" {
  command = plan
  variables {
    restore = { source_name = "matrix-original", at = "yesterday" }
  }
  expect_failures = [var.restore]
}
