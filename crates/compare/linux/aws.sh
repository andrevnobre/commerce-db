#!/usr/bin/env bash
# The published runs, from start to end: creates one AWS machine, copies
# this checkout to it, installs (setup.sh), runs every comparison
# benchmark (runs.sh), copies the results back, and destroys everything
# it created, also when it fails or is interrupted.
#
#   crates/compare/linux/aws.sh
#
# Needs the AWS CLI with credentials allowed to create EC2 instances,
# key pairs and security groups in the default VPC, and ssh, scp, curl,
# git. Settings, from the environment:
#
#   AWS_REGION=us-east-1     TYPE=c7g.4xlarge     DISK_GB=100
#   DEST=docs/results/m6/linux     RUNS=3     ONLY=visible,failures,speed,resources
#   MAX_HOURS=12   the machine powers itself off and is terminated after this,
#                  whatever happens to this script
#   YES=1          do not ask before creating
#   UNITS="visible/tuned-2 speed/engine-1"
#                  only those runs (the command at the end of runs.log
#                  names the ones that failed)
#
# It runs for several hours. On macOS, `caffeinate -i crates/compare/linux/aws.sh`
# keeps the laptop awake; if the connection drops, it keeps polling.

set -euo pipefail
cd "$(dirname "$0")/../../.."

REGION=${AWS_REGION:-us-east-1}
TYPE=${TYPE:-c7g.4xlarge}
DISK_GB=${DISK_GB:-100}
DEST=${DEST:-docs/results/m6/linux}
MAX_HOURS=${MAX_HOURS:-12}
RUNS=${RUNS:-3}
ONLY=${ONLY:-visible,failures,speed,resources}
export AWS_REGION=$REGION AWS_PAGER=""

if [ -n "$(git status --porcelain)" ] && [ -z "${ALLOW_DIRTY:-}" ]; then
  echo "the checkout has uncommitted changes; commit them (the results name a commit)" >&2
  exit 1
fi
COMMIT=$(git rev-parse HEAD)

echo "This creates in $REGION, for at most $MAX_HOURS h:"
echo "  one $TYPE (Ubuntu 24.04, arm64) with a $DISK_GB GB gp3 disk,"
echo "  a key pair and a security group open to this machine's IP on port 22."
echo "It runs commit $COMMIT and copies the results into $DEST."
if [ -z "${YES:-}" ]; then
  read -r -p "Go on? [y/N] " answer
  [ "$answer" = y ] || exit 1
fi

NAME=commerce-db-bench-$(date +%s)
WORK=$(mktemp -d)
KEY=$WORK/key
INSTANCE= GROUP= KEYPAIR=

# Says what it removed, and loudly what it could not (an expired AWS
# session, say), with the commands that finish the job by hand.
cleanup() {
  set +e
  echo "cleaning up"
  local left=()
  if [ -n "$INSTANCE" ]; then
    if aws ec2 terminate-instances --instance-ids "$INSTANCE" > /dev/null &&
      aws ec2 wait instance-terminated --instance-ids "$INSTANCE"; then
      echo "  instance $INSTANCE terminated"
    else
      left+=("aws ec2 terminate-instances --region $REGION --instance-ids $INSTANCE")
    fi
  fi
  # The group cannot go while the instance holds it.
  if [ -n "$GROUP" ]; then
    if aws ec2 delete-security-group --group-id "$GROUP" > /dev/null; then
      echo "  security group $GROUP deleted"
    else
      left+=("aws ec2 delete-security-group --region $REGION --group-id $GROUP")
    fi
  fi
  if [ -n "$KEYPAIR" ]; then
    if aws ec2 delete-key-pair --key-name "$KEYPAIR" > /dev/null; then
      echo "  key pair $KEYPAIR deleted"
    else
      left+=("aws ec2 delete-key-pair --region $REGION --key-name $KEYPAIR")
    fi
  fi
  rm -rf "$WORK"
  if [ ${#left[@]} -gt 0 ]; then
    echo "NOT CLEANED UP; the machine still stops itself after $MAX_HOURS h. Run, in order:" >&2
    printf '  %s\n' "${left[@]}" >&2
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

AMI=$(aws ssm get-parameter --output text --query Parameter.Value \
  --name /aws/service/canonical/ubuntu/server/24.04/stable/current/arm64/hvm/ebs-gp3/ami-id)

aws ec2 create-key-pair --key-name "$NAME" --key-type ed25519 \
  --query KeyMaterial --output text > "$KEY"
KEYPAIR=$NAME
chmod 600 "$KEY"

VPC=$(aws ec2 describe-vpcs --filters Name=is-default,Values=true \
  --query 'Vpcs[0].VpcId' --output text)
GROUP=$(aws ec2 create-security-group --group-name "$NAME" --vpc-id "$VPC" \
  --description "commerce-db benchmark, ssh only" --query GroupId --output text)
MYIP=$(curl -fsS https://checkip.amazonaws.com)
aws ec2 authorize-security-group-ingress --group-id "$GROUP" \
  --protocol tcp --port 22 --cidr "$MYIP/32" > /dev/null

INSTANCE=$(aws ec2 run-instances --image-id "$AMI" --instance-type "$TYPE" \
  --key-name "$KEYPAIR" --security-group-ids "$GROUP" \
  --block-device-mappings "[{\"DeviceName\":\"/dev/sda1\",\"Ebs\":{\"VolumeSize\":$DISK_GB,\"VolumeType\":\"gp3\",\"DeleteOnTermination\":true}}]" \
  --instance-initiated-shutdown-behavior terminate \
  --user-data "$(printf '#!/bin/sh\nshutdown -h +%d\n' $((MAX_HOURS * 60)))" \
  --tag-specifications "ResourceType=instance,Tags=[{Key=Name,Value=$NAME}]" \
  --query 'Instances[0].InstanceId' --output text)
echo "instance $INSTANCE starting"
aws ec2 wait instance-running --instance-ids "$INSTANCE"
IP=$(aws ec2 describe-instances --instance-ids "$INSTANCE" \
  --query 'Reservations[0].Instances[0].PublicIpAddress' --output text)

SSH=(ssh -i "$KEY" -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="$WORK/known_hosts"
     -o ServerAliveInterval=30 -o ConnectTimeout=10 "ubuntu@$IP")
for _ in $(seq 1 60); do
  "${SSH[@]}" true 2> /dev/null && break
  sleep 5
done

echo "copying commit $COMMIT"
git archive --format=tar.gz HEAD | "${SSH[@]}" 'mkdir -p commerce-db && tar xzf - -C commerce-db'
echo "installing (about 10 minutes)"
"${SSH[@]}" 'cd commerce-db && crates/compare/linux/setup.sh' > "$WORK/setup.log" 2>&1 \
  || { tail -30 "$WORK/setup.log" >&2; exit 1; }

echo "running; progress every 5 minutes"
"${SSH[@]}" "cd commerce-db && (COMMIT=$COMMIT RUNS=$RUNS ONLY=$ONLY \
  nohup crates/compare/linux/runs.sh ${UNITS:-} > runs.out 2>&1 < /dev/null &)"
while ! "${SSH[@]}" 'test -f commerce-db/results/DONE' 2> /dev/null; do
  sleep 300
  "${SSH[@]}" 'tail -1 commerce-db/results/runs.log' 2> /dev/null || echo "(no answer; still polling)"
done

mkdir -p "$DEST"
"${SSH[@]}" 'tar czf - -C commerce-db/results .' | tar xzf - -C "$DEST"
echo "results in $DEST"
grep -E "FAILED|to run again" "$DEST/runs.log" || echo "no run failed"
