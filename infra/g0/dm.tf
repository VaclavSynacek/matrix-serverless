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

module "storage" {
  count         = var.dm_test_server_name == null ? 0 : 1
  source        = "../modules/storage"
  name          = "matrix-g0-dm-test"
  recovery_days = var.dm_recovery_days
}

moved {
  from = aws_dynamodb_table.dm_test[0]
  to   = module.storage[0].aws_dynamodb_table.matrix
}

resource "aws_iam_role" "dm_test" {
  count              = var.dm_test_server_name == null ? 0 : 1
  name_prefix        = "matrix-g0-dm-test-"
  assume_role_policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Principal = { Service = "lambda.amazonaws.com" }, Action = "sts:AssumeRole" }] })
}

resource "aws_cloudwatch_log_group" "dm_test" {
  count             = var.dm_test_server_name == null ? 0 : 1
  name              = "/aws/lambda/web/matrix-g0-native"
  retention_in_days = 3
}

resource "aws_iam_role_policy" "dm_test" {
  count = var.dm_test_server_name == null ? 0 : 1
  role  = aws_iam_role.dm_test[0].id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = ["s3:PutObject", "s3:GetObject", "s3:AbortMultipartUpload"], Resource = "${aws_s3_bucket.media_probe.arn}/matrix-media/*" },
    { Effect = "Allow", Action = ["logs:CreateLogStream", "logs:PutLogEvents"], Resource = "${aws_cloudwatch_log_group.dm_test[0].arn}:*" },
    { Effect = "Allow", Action = ["dynamodb:GetItem", "dynamodb:Query"], Resource = module.storage[0].table.arn },
    { Effect = "Allow", Action = ["dynamodb:DeleteItem"], Resource = module.storage[0].table.arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["session"] } } },
    { Effect = "Allow", Action = ["dynamodb:ConditionCheckItem"], Resource = module.storage[0].table.arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["roster", "credential", "account", "rooms#*", "private#*"] } } },
    { Effect = "Allow", Action = ["dynamodb:PutItem"], Resource = module.storage[0].table.arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["session", "room", "room#encrypted", "txn", "cross-signing", "device-keys#alice", "device-keys#bob", "one-time#alice", "one-time#bob"] } } },
    { Effect = "Allow", Action = ["dynamodb:UpdateItem"], Resource = module.storage[0].table.arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["room", "room#encrypted", "device-directory", "credential", "session"] } } },
    { Effect = "Allow", Action = ["dynamodb:PutItem", "dynamodb:UpdateItem"], Resource = module.storage[0].table.arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["txn", "inbox#*"] } } },
    { Effect = "Allow", Action = ["dynamodb:PutItem", "dynamodb:UpdateItem"], Resource = module.storage[0].table.arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["rooms#*", "private#*", "room-members#*", "device-keys#*", "one-time#*", "account-data#*", "backup#*", "key-signatures#*", "devices#*", "filters#*", "typing#*", "receipts#*"] } } }
  ] })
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
