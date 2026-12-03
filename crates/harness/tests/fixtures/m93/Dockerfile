FROM alpine:3.23
RUN apk add --no-cache openssh-server \
    && mkdir -p /root/.ssh /run/sshd /fixture /var/lib/dpkg \
    && chmod 700 /root/.ssh \
    && echo 'root:disabled-test-account' | chpasswd \
    && printf 'original\n' >/var/lib/dpkg/status \
    && printf 'old\n' >/fixture/compose-current
COPY shim /usr/local/bin/shim
RUN chmod 755 /usr/local/bin/shim \
    && for bin in apt-get sudo systemctl docker; do ln -s shim /usr/local/bin/$bin; done
CMD ["sh", "-ec", "ssh-keygen -A; cp /fixture-key.pub /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys; exec /usr/sbin/sshd -D -e -o PasswordAuthentication=no -o PermitRootLogin=prohibit-password -o AllowAgentForwarding=no -o AllowTcpForwarding=no"]
