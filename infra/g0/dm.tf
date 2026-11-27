variable "dm_test_server_name" {
  description = "Enable the disposable, unencrypted DM fixture with this server name. Use an already assigned staging hostname. Null keeps the platform probe."
  type        = string
  default     = null
  validation {
    condition     = var.dm_test_server_name == null ? true : can(regex("^[a-z0-9][a-z0-9.-]{0,251}[a-z0-9]$", var.dm_test_server_name))
    error_message = "Use a lowercase DNS hostname, without a port, scheme or path."
  }
}

variable "experimental_rooms" {
  description = "Enable experimental local private rooms for managed users. Their timelines accept ciphertext only; general room key sharing is not enabled yet."
  type        = bool
  default     = false
}

variable "dm_test_encrypted" {
  description = "Serve the separate encrypted DM test room instead of the plaintext fixture."
  type        = bool
  default     = false
}

variable "dm_recovery_days" {
  description = "Enable DynamoDB point-in-time recovery for a staging restore rehearsal; null leaves it disabled."
  type        = number
  default     = null
  validation {
    condition     = var.dm_recovery_days == null ? true : var.dm_recovery_days >= 1 && var.dm_recovery_days <= 35 && floor(var.dm_recovery_days) == var.dm_recovery_days
    error_message = "Use a whole number of recovery days from 1 through 35, or null."
  }
}

variable "staging_push_archive" {
  description = "Opt in to live Android push rehearsal for the disposable managed stack."
  type        = string
  default     = null
}

module "storage" {
  count         = var.dm_test_server_name == null ? 0 : 1
  source        = "../modules/storage"
  name          = "matrix-g0-dm-test"
  recovery_days = var.dm_recovery_days
  push_stream   = var.staging_push_archive != null
}

module "push" {
  count      = var.staging_push_archive == null ? 0 : 1
  source     = "../modules/push"
  name       = "matrix-g0"
  archive    = var.staging_push_archive
  table_name = module.storage[0].table.name
  table_arn  = module.storage[0].table.arn
  stream_arn = module.storage[0].table.stream_arn
  server     = var.dm_test_server_name
}

moved {
  from = aws_dynamodb_table.dm_test[0]
  to   = module.storage[0].aws_dynamodb_table.matrix
}

module "runtime_role" {
  count              = var.dm_test_server_name == null ? 0 : 1
  source             = "../modules/runtime-role"
  role_prefix        = "matrix-g0-dm-test-"
  function_name      = "matrix-g0-native"
  table_arn          = module.storage[0].table.arn
  media_arn          = module.media.bucket.arn
  log_retention_days = 3
}

moved {
  from = aws_iam_role.dm_test[0]
  to   = module.runtime_role[0].aws_iam_role.runtime
}

moved {
  from = aws_cloudwatch_log_group.dm_test[0]
  to   = module.runtime_role[0].aws_cloudwatch_log_group.runtime
}

moved {
  from = aws_iam_role_policy.dm_test[0]
  to   = module.runtime_role[0].aws_iam_role_policy.runtime
}

variable "users" {
  description = "Managed Matrix account roster. Null selects the legacy Alice/Bob staging fixture only."
  type        = map(object({ display_name = string }))
  default     = null
}

module "users" {
  count      = var.dm_test_server_name != null && var.users != null ? 1 : 0
  source     = "../modules/users"
  table_name = module.storage[0].table.name
  users      = var.users
}

variable "dm_test_password_hashes" {
  description = "Argon2id verifiers for generated, disposable Alice and Bob passwords. Verifiers are stored in local OpenTofu state; never reuse real passwords."
  type        = map(string)
  sensitive   = true
  default     = {}
}

resource "aws_dynamodb_table_item" "dm_test_account" {
  for_each   = var.dm_test_server_name == null || var.users != null ? toset([]) : toset(["alice", "bob"])
  table_name = module.storage[0].table.name
  hash_key   = module.storage[0].table.hash_key
  range_key  = module.storage[0].table.range_key
  item = jsonencode({
    pk            = { S = "account" }
    sk            = { S = each.key }
    password_hash = { S = lookup(var.dm_test_password_hashes, each.key, "") }
  })
  lifecycle {
    precondition {
      condition     = startswith(lookup(var.dm_test_password_hashes, each.key, ""), "$argon2id$")
      error_message = "Generate an Argon2id password verifier for each disposable account before enabling the DM fixture."
    }
  }
}

output "dm_test_table" {
  value = try(module.storage[0].table.name, null)
}
